use super::*;

/// How an import specifier was matched to an indexed file path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ImportMatchKind {
    /// Matched via language-specific path rules, manifests, package headers, or
    /// configured source/include roots.
    Exact,
    /// Matched only by probing the unique basename across the indexed
    /// repository (allowed only for C-family headers and Erlang includes).
    BasenameFallback,
}

/// An indexed target path produced by import resolution together with its match
/// provenance.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct ResolvedImportTarget {
    pub(super) path: String,
    pub(super) kind: ImportMatchKind,
}

impl ResolvedImportTarget {
    pub(super) fn exact(path: String) -> Self {
        Self {
            path,
            kind: ImportMatchKind::Exact,
        }
    }

    pub(super) fn basename_fallback(path: String) -> Self {
        Self {
            path,
            kind: ImportMatchKind::BasenameFallback,
        }
    }

    pub(super) fn is_exact(&self) -> bool {
        self.kind == ImportMatchKind::Exact
    }

    pub(super) fn into_path(self) -> String {
        self.path
    }
}

impl Resolver {
    /// Every indexed file an absolute Python module path may name, in the order
    /// [`Self::resolve_import_path`] tries them: the manifest or package source
    /// roots, then the repository root, `src/`, and the importer's own
    /// directory. The first is the answer the import walk gives; a caller that
    /// must not guess between roots asks for all of them.
    pub(super) fn python_absolute_module_files(
        &self,
        current_file: &str,
        specifier: &str,
    ) -> Vec<String> {
        let dir = Self::parent_dir(current_file);
        let py_path = specifier.replace('.', "/");
        let mut files: Vec<String> = self.python_root_candidates(current_file, &py_path);
        files.extend([
            format!("{}.py", py_path),
            format!("{}/__init__.py", py_path),
            format!("src/{}.py", py_path),
            format!("src/{}/__init__.py", py_path),
            format!("{}/{}.py", dir, py_path),
            format!("{}/{}/__init__.py", dir, py_path),
        ]);
        let mut seen = BTreeSet::new();
        files.retain(|cand| self.file_symbols.contains_key(cand) && seen.insert(cand.clone()));
        files
    }

    pub(super) fn resolve_import_path(
        &self,
        current_file: &str,
        lang: &str,
        specifier: &str,
    ) -> Option<ResolvedImportTarget> {
        let clean_spec = specifier.trim_matches(|c| c == '\'' || c == '"');
        let dir = Self::parent_dir(current_file);

        // The family, not a hand-listed set of grammar keys. The list this
        // replaces omitted `jsx` (which `from_lang` has always treated as
        // JS/TS) and every embedded-script host, so a `.svelte` file's
        // `import { helper } from "./helpers"` was classified as an *external*
        // import — the corpus was told a local file came from outside it.
        if LangFamily::from_lang(lang) == LangFamily::JsTs && clean_spec.starts_with('.') {
            let base = Self::normalize_rel(&dir, clean_spec)?;
            // NodeNext writes the extension the *emitted* file will have:
            // `'./arrows.js'` names `arrows.ts`. TypeScript tries the source
            // sibling first, so for a TS importer it goes before the literal
            // path; a JS importer names the file it wrote and only falls back.
            let source_sibling = |this: &Self| {
                Self::nodenext_source_siblings(&base)
                    .into_iter()
                    .find(|candidate| this.file_symbols.contains_key(candidate))
            };
            let from_ts = matches!(lang, "typescript" | "tsx");
            if from_ts {
                if let Some(found) = source_sibling(self) {
                    return Some(ResolvedImportTarget::exact(found));
                }
            }
            for cand in Self::js_module_candidates(&base) {
                if self.file_symbols.contains_key(&cand) {
                    return Some(ResolvedImportTarget::exact(cand));
                }
            }
            if !from_ts {
                if let Some(found) = source_sibling(self) {
                    return Some(ResolvedImportTarget::exact(found));
                }
            }
        }
        // Root-relative `<script src="/...">` specifiers in standalone HTML
        // resolve against the repository root first (e.g. `/harness/Primitives.ts`,
        // `/src/main.ts`), then `public/` (Vite/SvelteKit static root, e.g.
        // `/theme-boot.js` -> `public/theme-boot.js`), then the HTML file's own
        // directory as a fallback for self-contained example/sub-app roots.
        if lang == "html" && clean_spec.starts_with('/') && !clean_spec.starts_with("//") {
            let stripped = clean_spec.trim_start_matches('/');
            if let Some(root_rel) = Self::normalize_rel("", stripped) {
                let mut bases = vec![root_rel.clone(), format!("public/{root_rel}")];
                if !dir.is_empty() {
                    if let Some(local_base) = Self::normalize_rel(&dir, &root_rel) {
                        if !bases.contains(&local_base) {
                            bases.push(local_base);
                        }
                    }
                }
                for base in bases {
                    for cand in Self::js_module_candidates(&base) {
                        if self.file_symbols.contains_key(&cand) {
                            return Some(ResolvedImportTarget::exact(cand));
                        }
                    }
                    if let Some(found) = Self::nodenext_source_siblings(&base)
                        .into_iter()
                        .find(|candidate| self.file_symbols.contains_key(candidate))
                    {
                        return Some(ResolvedImportTarget::exact(found));
                    }
                }
            }
        }
        // A non-relative specifier names a file in this tree only through the
        // config that governs the importer: `paths`, then `baseUrl`.
        if LangFamily::from_lang(lang) == LangFamily::JsTs && !clean_spec.starts_with('.') {
            if let Some(mapped) = self.resolve_ts_mapped(current_file, clean_spec) {
                return Some(ResolvedImportTarget::exact(mapped));
            }
            if let Some(package) = self.resolve_workspace_package(clean_spec) {
                return Some(ResolvedImportTarget::exact(package));
            }
        }

        // Shell `source` / `.` names a **path**, not a module, and it is the one
        // import form whose base directory is the runtime working directory
        // rather than anything written down.
        //
        // There was no arm here at all, so every specifier
        // `langimports::shell` extracted resolved to nothing. `shell` still
        // declares `Capability::Imports`, which is what makes that silent: SQL
        // declines the capability and is charged `import_blind`, so a `.sql`
        // file nothing imports is excluded from the finding with a reason,
        // while a `.sh` file nothing *could* import was reported as unwired on
        // the strength of a lookup that never had an arm to run.
        //
        // Measured on this repository: `rust/verify.sh` and
        // `rust/tools/memory_model_probe.sh` both `. tools/peak_rss.sh`, and
        // the sourced file was an unwired candidate. Worse than the missing
        // edge, the `peak_rss_bytes` calls it defines fanned out through the
        // global tier onto **six archived copies** under
        // `benchmarks/results/competition/*/peak_rss.sh` — the stale artifacts
        // absorbed the edges the live file should have had.
        //
        // The specifier is tried against each ancestor directory of the
        // sourcing script, nearest first. A script that sources a relative path
        // has almost always `cd`-ed somewhere inside its own tree first
        // (`verify.sh` opens with `cd "$(dirname "$0")"`), and the ancestor walk
        // is the bounded way to say that without guessing at a cwd: it cannot
        // reach outside the repository, it cannot invent a file — the indexed
        // universe decides — and nearest-first makes the most specific match
        // win. An absolute or `$`-bearing specifier never arrives: the
        // extractor refuses those rather than emitting a path the author did
        // not write.
        if lang == "shell" {
            let mut probe = dir.clone();
            loop {
                if let Some(candidate) = Self::normalize_rel(&probe, clean_spec) {
                    if self.file_symbols.contains_key(&candidate) {
                        return Some(ResolvedImportTarget::exact(candidate));
                    }
                }
                match probe.rsplit_once('/') {
                    Some((parent, _)) if !parent.is_empty() => probe = parent.to_string(),
                    _ => break,
                }
            }
        }

        if lang == "python" {
            let dots = clean_spec.chars().take_while(|c| *c == '.').count();
            if dots > 0 {
                // A relative import names a module of the importer's own
                // package, climbing one package level per extra dot. The base
                // goes through `normalize_rel`, the single owner of `.`/`..`
                // handling: a climb past the repository root is `None`, and
                // the root directory is the empty base, not `"."`. Only the
                // two forms a module can take are probed, and a miss ends the
                // lookup: a missing sibling must not fall through into
                // `src/<pkg>/` or `<dir>/<dir>/`, which name other modules.
                let tail = clean_spec[dots..].replace('.', "/");
                let climb = "../".repeat(dots - 1);
                let base = Self::normalize_rel(&dir, &format!("{climb}{tail}"))?;
                // A bare `.`/`..` names the package itself, so only its
                // `__init__.py` can be the answer: a stray `pkg.py` beside
                // the `pkg/` directory is a different module.
                let candidates = if base.is_empty() {
                    vec!["__init__.py".to_string()]
                } else if tail.is_empty() {
                    vec![format!("{base}/__init__.py")]
                } else {
                    vec![format!("{base}.py"), format!("{base}/__init__.py")]
                };
                return candidates
                    .into_iter()
                    .find(|cand| self.file_symbols.contains_key(cand))
                    .map(ResolvedImportTarget::exact);
            }
            if let Some(found) = self
                .python_absolute_module_files(current_file, clean_spec)
                .into_iter()
                .next()
            {
                return Some(ResolvedImportTarget::exact(found));
            }
        }

        // X41. `use` now arrives here as a real module path, so the three
        // module roots it can name have to be answerable **bare** as well as
        // prefixed: `use super::*;` inside `mod tests { … }` is rewritten by
        // the extractor to the bare `self`, naming the file it is written in.
        if lang == "rust" {
            if clean_spec == "self" {
                return self
                    .file_symbols
                    .contains_key(current_file)
                    .then(|| ResolvedImportTarget::exact(current_file.to_string()));
            }
            if clean_spec == "crate" {
                let roots = self.rust_module_graph.crate_roots_of(current_file);
                if let Some(first) = roots.into_iter().next() {
                    if self.file_symbols.contains_key(&first) {
                        return Some(ResolvedImportTarget::exact(first));
                    }
                }
                let mut roots = Vec::new();
                self.consider_crate_root_files(&mut roots, current_file);
                if let Some(first) = roots.into_iter().next() {
                    return Some(ResolvedImportTarget::exact(first));
                }
            }
            if clean_spec == "super" {
                let parents = self.rust_module_graph.parent_files_of(current_file);
                if parents.len() == 1 {
                    if self.file_symbols.contains_key(&parents[0]) {
                        return Some(ResolvedImportTarget::exact(parents[0].clone()));
                    }
                } else if parents.is_empty() {
                    for module_dir in self
                        .rust_module_dirs(current_file)
                        .iter()
                        .map(|module_dir| Self::parent_dir(module_dir))
                    {
                        for candidate in [
                            format!("{module_dir}/mod.rs"),
                            format!("{module_dir}.rs"),
                            format!("{module_dir}/lib.rs"),
                            format!("{module_dir}/main.rs"),
                        ] {
                            if self.file_symbols.contains_key(&candidate) {
                                return Some(ResolvedImportTarget::exact(candidate));
                            }
                        }
                    }
                }
            }
        }

        if lang == "rust" && clean_spec.starts_with("crate::") {
            let crate_tail = clean_spec.strip_prefix("crate::")?;
            let mut parts: Vec<&str> = crate_tail.split("::").collect();
            self.trim_to_indexed_depth(&mut parts);
            while !parts.is_empty() {
                let mut graph_files: Vec<String> = self
                    .rust_module_graph
                    .resolve_crate_path(current_file, &parts)
                    .into_iter()
                    .filter(|(file, inline)| {
                        inline.is_empty() && self.file_symbols.contains_key(file)
                    })
                    .map(|(file, _)| file)
                    .collect();
                graph_files.sort();
                graph_files.dedup();
                if graph_files.len() == 1 {
                    return Some(ResolvedImportTarget::exact(graph_files.remove(0)));
                }
                let rust_path = parts.join("/");
                for root in self.rust_module_graph.crate_src_dirs_of(current_file) {
                    let candidates = [
                        Self::rel_join(&root, &format!("{rust_path}.rs")),
                        Self::rel_join(&root, &format!("{rust_path}/mod.rs")),
                    ];
                    for cand in &candidates {
                        if self.file_symbols.contains_key(cand)
                            && !self
                                .rust_module_graph
                                .is_owned_by_disjoint_crate(current_file, cand)
                        {
                            return Some(ResolvedImportTarget::exact(cand.clone()));
                        }
                    }
                }
                parts.pop();
            }
        }

        let rust_uniform_path = lang == "rust"
            && !clean_spec.is_empty()
            && !clean_spec.starts_with("crate::")
            && !matches!(clean_spec, "self" | "super" | "crate");
        if lang == "rust"
            && (clean_spec.starts_with("self::")
                || clean_spec.starts_with("super::")
                || rust_uniform_path)
        {
            let mut tail = clean_spec;
            let mut hops = 0usize;
            if let Some(stripped) = tail.strip_prefix("self::") {
                tail = stripped;
            } else {
                while let Some(stripped) = tail.strip_prefix("super::") {
                    hops += 1;
                    tail = stripped;
                }
            }
            let mut parts: Vec<&str> = tail.split("::").collect();
            self.trim_to_indexed_depth(&mut parts);
            if hops > 0 {
                let mut probe = parts.clone();
                while !probe.is_empty() {
                    let mut graph_files: Vec<String> = self
                        .rust_module_graph
                        .resolve_rel_path(current_file, hops, &probe)
                        .into_iter()
                        .filter(|(file, inline)| {
                            inline.is_empty() && self.file_symbols.contains_key(file)
                        })
                        .map(|(file, _)| file)
                        .collect();
                    graph_files.sort();
                    graph_files.dedup();
                    if graph_files.len() == 1 {
                        return Some(ResolvedImportTarget::exact(graph_files.remove(0)));
                    }
                    probe.pop();
                }
            }
            let bases: Vec<String> = self
                .rust_module_graph
                .child_base_dirs(current_file, rust_uniform_path && hops == 0)
                .into_iter()
                .map(|mut module_dir| {
                    for _ in 0..hops {
                        module_dir = Self::parent_dir(&module_dir);
                    }
                    module_dir
                })
                .collect();
            while !parts.is_empty() {
                let module_path = parts.join("/");
                for module_dir in &bases {
                    let Some(base) = Self::normalize_rel(module_dir, &module_path) else {
                        continue;
                    };
                    for candidate in [base.clone(), format!("{base}.rs"), format!("{base}/mod.rs")]
                    {
                        if self.file_symbols.contains_key(&candidate) {
                            return Some(ResolvedImportTarget::exact(candidate));
                        }
                    }
                }
                parts.pop();
            }
        }

        if lang == "rust" {
            let (head, tail) = clean_spec.split_once("::").unwrap_or((clean_spec, ""));
            if let Some(Some(root)) = self.rust_crate_root_for(current_file, head) {
                let root = root.clone();
                let lib_file = self.rust_library_file(&root);
                let mut parts: Vec<&str> = if tail.is_empty() {
                    Vec::new()
                } else {
                    tail.split("::").collect()
                };
                self.trim_to_indexed_depth(&mut parts);
                while !parts.is_empty() {
                    if let Some((file, _inline)) = self
                        .rust_module_graph
                        .resolve_from_crate_root_file(&lib_file, &parts)
                        .filter(|(file, inline)| {
                            inline.is_empty() && self.file_symbols.contains_key(file)
                        })
                    {
                        return Some(ResolvedImportTarget::exact(file));
                    }
                    let module_path = parts.join("/");
                    for candidate in [
                        Self::rel_join(&root, &format!("{module_path}.rs")),
                        Self::rel_join(&root, &format!("{module_path}/mod.rs")),
                    ] {
                        if self.file_symbols.contains_key(&candidate) {
                            return Some(ResolvedImportTarget::exact(candidate));
                        }
                    }
                    parts.pop();
                }
                for candidate in [lib_file, Self::rel_join(&root, "main.rs")] {
                    if self.file_symbols.contains_key(&candidate) {
                        return Some(ResolvedImportTarget::exact(candidate));
                    }
                }
            }
        }

        if lang == "powershell" {
            if let Some(rule) = crate::importpath::rule_for(lang) {
                if let Some(found) = self.resolve_powershell_import_path(&dir, rule, clean_spec) {
                    return Some(ResolvedImportTarget::exact(found));
                }
                if crate::importpath::is_relative_specifier(clean_spec) {
                    return None;
                }
            }
        }

        // W0.3 move 2: the thirteen languages whose import extraction landed
        // with this rung. Table-driven rather than thirteen more blocks above,
        // because they differ only in separator, extensions and build roots —
        // see `importpath`, which owns the table and the candidate order.
        if let Some(rule) = crate::importpath::rule_for(lang) {
            let spec = crate::importpath::strip_dart_package_prefix(clean_spec)
                .filter(|_| lang == "dart")
                .unwrap_or(clean_spec);
            // PHP `use` imports query `PhpNamespaceIndex` first so non-PSR-4
            // layouts (WordPress, Magento, custom autoloaders) resolve directly
            // to the declaring file and duplicate FQNs abstain cleanly (unless
            // a governing Composer mapping names one of them). Only
            // when the namespace index has no match do we fall back to Composer
            // PSR-4/PSR-0 manifest rules (`php_composer_candidates`) and static
            // PHP roots.
            let php_is_use_spec = lang == "php"
                && !crate::importpath::is_relative_specifier(spec)
                && !spec.ends_with(".php")
                && !spec.contains('/');
            if php_is_use_spec {
                match self.resolve_php_use_file(spec) {
                    php_namespace::PhpUseFileLookup::Unique(file) => {
                        return Some(ResolvedImportTarget::exact(file));
                    }
                    // Duplicate FQN declarations: never picked by input
                    // order. Composer's autoload rules are what PHP itself
                    // loads, so the first governing PSR-4/PSR-0 candidate
                    // that is one of the declaring files decides; with no
                    // such candidate the import abstains.
                    php_namespace::PhpUseFileLookup::Ambiguous(declaring) => {
                        return self
                            .php_composer_candidates(current_file, spec)
                            .into_iter()
                            .find(|candidate| declaring.contains(candidate))
                            .map(ResolvedImportTarget::exact);
                    }
                    php_namespace::PhpUseFileLookup::NotFound => {}
                }
            }
            let mut candidates = crate::importpath::candidates(rule, &dir, spec);
            // A Gradle module's own source roots: `core/src/main/java/com/..`.
            // The list is the settings script's `include` statements, so a
            // module nothing includes is not probed. Ahead of all of them,
            // the importer's own source set and its module's `main`: a
            // product flavor sees itself and `main`, never a sibling flavor.
            if matches!(lang, "kotlin" | "java") {
                let own = crate::importpath::source_set_candidates(rule, current_file, spec);
                candidates.splice(0..0, own);
                candidates.extend(crate::importpath::module_candidates(
                    rule,
                    &self.gradle_module_dirs,
                    spec,
                ));
            }
            if lang == "php" && !crate::importpath::is_relative_specifier(spec) {
                let composer = self.php_composer_candidates(current_file, spec);
                if !composer.is_empty() {
                    let mut merged: Vec<String> = Vec::with_capacity(
                        (composer.len() + candidates.len())
                            .min(crate::importpath::MAX_CANDIDATES_PER_SPECIFIER),
                    );
                    for candidate in composer.into_iter().chain(candidates) {
                        if merged.len() >= crate::importpath::MAX_CANDIDATES_PER_SPECIFIER {
                            break;
                        }
                        if !merged.contains(&candidate) {
                            merged.push(candidate);
                        }
                    }
                    candidates = merged;
                }
            }
            for candidate in &candidates {
                if self.file_symbols.contains_key(candidate) {
                    return Some(ResolvedImportTarget::exact(candidate.clone()));
                }
            }
            // Last rung: a candidate's *basename* naming exactly one indexed
            // file. This is what makes `#include "util.h"` from a target built
            // with `-Isrc/core` resolve without the resolver knowing the build
            // system's include path, and `-include_lib("kernel/include/x.hrl")`
            // resolve without knowing where the application was unpacked.
            //
            // Guarded on uniqueness, not on plausibility. Two files named
            // `util.h` mean this rung abstains — which is the same answer the
            // ambiguity ladder gives elsewhere in this resolver, and the reason
            // it can be trusted at all: it never picks a winner.
            if !crate::importpath::is_relative_specifier(spec)
                && crate::importpath::stem_rung_allowed(lang)
            {
                for candidate in &candidates {
                    let basename = candidate.rsplit('/').next().unwrap_or(candidate);
                    if let Some(Some(unique)) = self.unique_basename.get(basename) {
                        return Some(ResolvedImportTarget::basename_fallback(unique.clone()));
                    }
                }
            }
        }

        None
    }

    /// Candidate PHP file paths rewritten through governing `composer.json`
    /// PSR-4 and PSR-0 mappings, ordered deepest-manifest-first and
    /// longest-prefix-first, bounded by `MAX_CANDIDATES_PER_SPECIFIER`.
    fn php_composer_candidates(&self, current_file: &str, specifier: &str) -> Vec<String> {
        use devmap_extract::composer::ComposerAutoloadStandard;

        if self.composer_manifests.is_empty() {
            return Vec::new();
        }
        let spec = specifier.trim().trim_start_matches('\\');
        if spec.is_empty() || spec.contains('/') || spec.ends_with(".php") {
            return Vec::new();
        }

        let mut out: Vec<String> = Vec::new();
        for manifest in &self.composer_manifests {
            let governs = manifest.dir.is_empty()
                || current_file
                    .strip_prefix(manifest.dir.as_str())
                    .is_some_and(|rest| rest.starts_with('/'));
            if !governs {
                continue;
            }

            let mut matched: Vec<(
                usize,
                usize,
                &devmap_extract::composer::ComposerAutoloadEntry,
            )> = Vec::new();
            for (index, entry) in manifest.entries.iter().enumerate() {
                let is_match = match entry.standard {
                    ComposerAutoloadStandard::Psr4 => {
                        entry.prefix.is_empty()
                            || spec
                                .strip_prefix(entry.prefix.as_str())
                                .is_some_and(|rest| !rest.is_empty())
                    }
                    ComposerAutoloadStandard::Psr0 => {
                        entry.prefix.is_empty()
                            || (spec.starts_with(entry.prefix.as_str())
                                && (entry.prefix.ends_with(['\\', '_'])
                                    || spec[entry.prefix.len()..].starts_with(['\\', '_'])))
                    }
                };
                if is_match {
                    matched.push((entry.prefix.len(), index, entry));
                }
            }

            matched.sort_by(|left, right| {
                right
                    .0
                    .cmp(&left.0)
                    .then_with(|| left.2.standard.cmp(&right.2.standard))
                    .then_with(|| left.1.cmp(&right.1))
            });

            for (_, _, entry) in matched {
                let rel_path = match entry.standard {
                    ComposerAutoloadStandard::Psr4 => {
                        let remainder = if entry.prefix.is_empty() {
                            spec
                        } else {
                            let Some(rest) = spec.strip_prefix(entry.prefix.as_str()) else {
                                continue;
                            };
                            rest
                        };
                        let remainder = remainder.trim_start_matches('\\');
                        if remainder.is_empty() {
                            continue;
                        }
                        format!("{}.php", remainder.replace('\\', "/"))
                    }
                    ComposerAutoloadStandard::Psr0 => {
                        let rel = match spec.rsplit_once('\\') {
                            Some((ns, class_name)) => format!(
                                "{}/{}",
                                ns.replace('\\', "/"),
                                class_name.replace('_', "/")
                            ),
                            None => spec.replace('_', "/"),
                        };
                        format!("{rel}.php")
                    }
                };

                for base_dir in &entry.paths {
                    if out.len() >= crate::importpath::MAX_CANDIDATES_PER_SPECIFIER {
                        return out;
                    }
                    if let Some(candidate) = Self::normalize_rel(base_dir, &rel_path) {
                        if !candidate.is_empty() && !out.contains(&candidate) {
                            out.push(candidate);
                        }
                    }
                }
            }
        }
        out
    }

    /// Targeted PowerShell import resolver for dot-sources and `Import-Module`.
    ///
    /// Probes:
    /// 1. The importing file's own directory (`<base><ext>` and module-directory
    ///    entry files `<base>/<Name>.psm1`, `<base>/<Name>.psd1`).
    /// 2. For relative specifiers (`./`, `../`, `.\`, `..\`), stops immediately
    ///    so a missing relative path never falls back to ancestor directories,
    ///    repository roots, or unique-basename matching.
    /// 3. Ancestor directories of the importing file (nearest parent first) for
    ///    non-relative dot-sources and module imports.
    /// 4. Conventional PowerShell script/module roots (`rule.roots`) for both
    ///    direct files and module-directory entry files.
    fn resolve_powershell_import_path(
        &self,
        dir: &str,
        rule: &crate::importpath::ImportPathRule,
        spec: &str,
    ) -> Option<String> {
        let spec = spec.trim();
        if spec.is_empty() {
            return None;
        }
        let probe_base = |base: &str| -> Option<String> {
            if base.is_empty() {
                return None;
            }
            for ext in rule.extensions {
                let candidate = format!("{base}{ext}");
                if self.file_symbols.contains_key(&candidate) {
                    return Some(candidate);
                }
            }
            let leaf = base.rsplit('/').next().unwrap_or(base);
            let has_ps_ext = leaf.rsplit_once('.').is_some_and(|(_, ext)| {
                ext.eq_ignore_ascii_case("ps1")
                    || ext.eq_ignore_ascii_case("psm1")
                    || ext.eq_ignore_ascii_case("psd1")
            });
            if !leaf.is_empty() && !has_ps_ext {
                for entry_ext in [".psm1", ".psd1"] {
                    let candidate = format!("{base}/{leaf}{entry_ext}");
                    if self.file_symbols.contains_key(&candidate) {
                        return Some(candidate);
                    }
                }
            }
            None
        };

        // 1. Importing file's own directory first.
        if let Some(base) = Self::normalize_rel(dir, spec) {
            if let Some(found) = probe_base(&base) {
                return Some(found);
            }
        }
        if crate::importpath::is_relative_specifier(spec) {
            return None;
        }

        // 2. Ancestor directories of the importing file (nearest parent first).
        let mut ancestor = dir;
        while let Some((parent, _)) = ancestor.rsplit_once('/') {
            if parent.is_empty() {
                break;
            }
            if let Some(base) = Self::normalize_rel(parent, spec) {
                if let Some(found) = probe_base(&base) {
                    return Some(found);
                }
            }
            ancestor = parent;
        }

        // 3. Conventional PowerShell script/module roots.
        for root in rule.roots {
            if let Some(base) = Self::normalize_rel(root, spec) {
                if let Some(found) = probe_base(&base) {
                    return Some(found);
                }
            }
        }
        None
    }
}
