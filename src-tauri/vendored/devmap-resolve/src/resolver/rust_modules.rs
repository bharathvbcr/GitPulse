use super::*;

impl Resolver {
    /// Delegates to `importpath::normalize_rel`, which is the single owner.
    ///
    /// The two implementations were identical when the table-driven ladder
    /// landed, and two identical copies of path normalisation is how a resolver
    /// starts answering two different questions about one `..`.
    pub(super) fn normalize_rel(base_dir: &str, spec: &str) -> Option<String> {
        crate::importpath::normalize_rel(base_dir, spec)
    }

    /// The directories a Rust module's children can live in, best first.
    ///
    /// `src/lib.rs` and `src/deep/mod.rs` keep their children in their own
    /// directory; `src/deep/leaf.rs` keeps them in `src/deep/leaf/`. The second
    /// is the rule the module system states and the one this resolver never
    /// applied — it used the file's directory for both, so `super::sibling`
    /// written in `src/deep/leaf.rs` probed `src/sibling.rs` when the statement
    /// names `src/deep/sibling.rs`.
    ///
    /// Both readings are returned rather than one chosen, because "is this file
    /// a crate root" is not decidable from its path: `lib.rs` and `main.rs` are,
    /// and so is every file directly under `tests/`, `benches/`, `examples/` and
    /// `src/bin/` — a list that goes stale against Cargo's auto-discovery and
    /// against a hand-written `[[test]] path = …`. The module-system reading is
    /// tried first and the indexed file universe decides; neither can invent a
    /// file that is not there, so the worst case is the answer this rung gave
    /// before.
    pub(super) fn rust_module_dirs(&self, file: &str) -> Vec<String> {
        self.rust_module_graph.child_base_dirs(file, false)
    }

    /// `rest` under the repo-relative directory `dir`; the root is `""`.
    pub(super) fn rel_join(dir: &str, rest: &str) -> String {
        if dir.is_empty() {
            rest.to_string()
        } else {
            format!("{dir}/{rest}")
        }
    }

    /// The files a crate rooted at `src_root` may be entered through, library
    /// first: the `[lib] path` a manifest declares there, else `lib.rs`, then
    /// `main.rs`, then any binary root a manifest declares there.
    pub(super) fn rust_root_file_candidates(&self, src_root: &str) -> Vec<String> {
        let mut files = Vec::new();
        match self.rust_declared_libs.get(src_root) {
            Some(lib) => files.push(lib.clone()),
            None => files.push(Self::rel_join(src_root, "lib.rs")),
        }
        files.push(Self::rel_join(src_root, "main.rs"));
        for declared in self.rust_declared_roots.get(src_root).into_iter().flatten() {
            if !files.contains(declared) {
                files.push(declared.clone());
            }
        }
        files
    }

    /// The library root of the crate at `src_root`: what a bare crate name is.
    pub(super) fn rust_library_file(&self, src_root: &str) -> String {
        self.rust_declared_libs
            .get(src_root)
            .cloned()
            .unwrap_or_else(|| Self::rel_join(src_root, "lib.rs"))
    }

    /// The directory this file's own child modules live in.
    ///
    /// The first reading of [`Self::rust_module_dirs`]: a `mod.rs` / `lib.rs` /
    /// `main.rs` keeps children beside itself, and a leaf keeps them in its
    /// nested directory. The second reading is the parent directory, which the
    /// import rung still tries so an old `use` does not go missing. A *call*
    /// must not use it. `helper::run()` in `ledger/bindings.rs` is not the
    /// sibling `ledger/helper.rs`; that path is `super::helper`.
    pub(super) fn rust_call_base(&self, file: &str) -> String {
        self.rust_module_dirs(file)
            .into_iter()
            .next()
            .unwrap_or_else(|| Self::parent_dir(file))
    }

    pub(super) fn rust_path_within_index(&self, path: &str) -> bool {
        let segments = path.split("::").count();
        segments > 0 && segments <= self.max_indexed_path_depth.get().saturating_add(2)
    }

    pub(super) fn rust_child_shapes(&self, file: &str, name: &str) -> usize {
        if !Self::is_plain_ident(name) {
            return 0;
        }
        let Some(joined) = Self::normalize_rel(&self.rust_call_base(file), name) else {
            return 0;
        };
        let mut shapes = 0usize;
        if self.file_symbols.contains_key(&format!("{joined}.rs")) {
            shapes += 1;
        }
        if self.file_symbols.contains_key(&format!("{joined}/mod.rs")) {
            shapes += 1;
        }
        shapes
    }

    /// Resolves a Rust crate name from `file`: checks the calling crate's
    /// `Cargo.toml` dependency map (handling `package = "..."` renames and
    /// `path = "..."` targets) before falling back to global `rust_crate_roots`.
    pub(super) fn rust_crate_root_for(&self, file: &str, name: &str) -> Option<&Option<String>> {
        if let Some(manifest) =
            devmap_extract::gomod::owning_rust_crate(&self.rust_manifest_crates, file)
        {
            if let Some(entry) = self
                .rust_crate_dep_roots
                .get(&manifest.dir)
                .and_then(|deps| deps.get(name))
            {
                return Some(entry);
            }
        }
        self.rust_crate_roots.get(name)
    }

    pub(super) fn rust_path_root(&self, file: &str, path: &str) -> RustPathRoot {
        let root = path.split("::").next().unwrap_or("");
        if matches!(root, "crate" | "self" | "super") {
            return RustPathRoot::Keyword;
        }
        let child = self.rust_child_shapes(file, root) > 0;
        match self.rust_crate_root_for(file, root) {
            Some(None) => RustPathRoot::Ambiguous,
            Some(Some(_)) if child => RustPathRoot::Ambiguous,
            Some(Some(src)) => RustPathRoot::Crate(src.clone()),
            None if child => RustPathRoot::Child,
            None => RustPathRoot::Unknown,
        }
    }

    pub(super) fn consider_indexed(&self, found: &mut Vec<String>, candidate: String) {
        if self.file_symbols.contains_key(&candidate) {
            found.push(candidate);
        }
    }

    /// The root file(s) `crate` names from `file`.
    pub(super) fn consider_crate_root_files(&self, found: &mut Vec<String>, file: &str) {
        let roots = self.rust_module_graph.crate_roots_of(file);
        if !roots.is_empty() {
            for candidate in roots {
                self.consider_indexed(found, candidate);
            }
            return;
        }
        for src_root in self.rust_module_graph.crate_src_dirs_of(file) {
            for candidate in self.rust_root_file_candidates(&src_root) {
                self.consider_indexed(found, candidate);
            }
        }
    }

    /// Every conventional file of the module whose directory is `dir`.
    ///
    /// More than one hit is ambiguity, not a preference: `work.rs` and
    /// `work/mod.rs` are both the module `work`, and picking either would
    /// invent the call's target.
    pub(super) fn consider_module_dir(&self, found: &mut Vec<String>, dir: &str) {
        let dir = dir.trim_end_matches('/');
        for candidate in [
            format!("{dir}/mod.rs"),
            format!("{dir}.rs"),
            format!("{dir}/lib.rs"),
            format!("{dir}/main.rs"),
        ] {
            self.consider_indexed(found, candidate);
        }
    }

    pub(super) fn consider_module_rel(&self, found: &mut Vec<String>, base: &str, tail: &str) {
        if tail.is_empty() || !tail.split("::").all(Self::is_plain_ident) {
            return;
        }
        let rel = tail.replace("::", "/");
        let Some(joined) = Self::normalize_rel(base, &rel) else {
            return;
        };
        self.consider_indexed(found, format!("{joined}.rs"));
        self.consider_indexed(found, format!("{joined}/mod.rs"));
    }

    /// The module file `tail` names below the one crate root in `roots`, when
    /// a segment is not a child module of the file before it but a module that
    /// file's glob re-export publishes: `pub use geo::*;` in `lib.rs` makes
    /// `crate::point` mean `geo`'s `mod point`. Each segment must name exactly
    /// one file, so a module two globs bring in is no answer. Empty on any
    /// doubt.
    pub(super) fn rust_module_through_globs_from(
        &self,
        caller: &str,
        site: super::rust_site_scope::Site,
        roots: &[String],
        tail: &str,
    ) -> Vec<String> {
        let [root] = roots else {
            return Vec::new();
        };
        let mut current = root.clone();
        for segment in tail.split("::") {
            let mut next = Vec::new();
            self.consider_module_rel(&mut next, &self.rust_call_base(&current), segment);
            // A name the file itself declares shadows anything a glob brings,
            // and a restricted explicit `use` of the same identifier collides
            // with globs over it.
            let collides = Self::glob_name_collides(
                &self.rust_restricted_claims,
                &format!("{current}::{segment}"),
            );
            if next.is_empty() && !collides && self.symbol_kind_in(&current, segment).is_none() {
                for glob in self.rust_module_globs.get(&current).into_iter().flatten() {
                    self.consider_module_rel(&mut next, &self.rust_call_base(glob), segment);
                }
                for entry in self
                    .rust_restricted_module_globs
                    .get(&current)
                    .into_iter()
                    .flatten()
                {
                    if self.rust_restricted_glob_visible_to(caller, site, entry) {
                        self.consider_module_rel(
                            &mut next,
                            &self.rust_call_base(&entry.target),
                            segment,
                        );
                    }
                }
            }
            next.sort();
            next.dedup();
            let [only] = next.as_slice() else {
                return Vec::new();
            };
            current = only.clone();
        }
        vec![current]
    }

    pub(super) fn rust_module_targets_from(
        &self,
        file: &str,
        site: super::rust_site_scope::Site,
        path: &str,
    ) -> Vec<(String, Vec<String>)> {
        let mut found = Vec::new();
        let inline_chain = self
            .rust_site_scope
            .get(file)
            .map(|s| s.inline_chain_at(site.pos))
            .unwrap_or_default();
        if path == "self" {
            if self.file_symbols.contains_key(file) {
                found.push((file.to_string(), Vec::new()));
            }
            return found;
        }
        if path == "crate" {
            let mut roots = Vec::new();
            self.consider_crate_root_files(&mut roots, file);
            return roots.into_iter().map(|r| (r, Vec::new())).collect();
        }
        if path == "super" {
            let graph_hits: Vec<(String, Vec<String>)> = self
                .rust_module_graph
                .resolve_rel_path(file, 1, &[])
                .into_iter()
                .filter(|(f, _)| self.file_symbols.contains_key(f))
                .collect();
            if !graph_hits.is_empty() {
                return graph_hits;
            }
            if self.rust_module_graph.crate_roots_of(file).is_empty() {
                let parent = Self::parent_dir(&self.rust_call_base(file));
                let mut dirs = Vec::new();
                self.consider_module_dir(&mut dirs, &parent);
                return dirs.into_iter().map(|d| (d, Vec::new())).collect();
            }
            return Vec::new();
        }
        if let Some(tail) = path.strip_prefix("crate::") {
            let segs: Vec<&str> = tail.split("::").collect();
            let graph_hits: Vec<(String, Vec<String>)> = self
                .rust_module_graph
                .resolve_crate_path(file, &segs)
                .into_iter()
                .filter(|(f, _)| self.file_symbols.contains_key(f))
                .collect();
            if !graph_hits.is_empty() {
                return graph_hits;
            }
            let mut roots = Vec::new();
            self.consider_crate_root_files(&mut roots, file);
            let glob_hits = self.rust_module_through_globs_from(file, site, &roots, tail);
            if !glob_hits.is_empty() {
                return glob_hits.into_iter().map(|f| (f, Vec::new())).collect();
            }
            let mut rel_hits = Vec::new();
            for src_root in self.rust_module_graph.crate_src_dirs_of(file) {
                self.consider_module_rel(&mut rel_hits, &src_root, tail);
            }
            rel_hits.retain(|cand| {
                !self
                    .rust_module_graph
                    .is_owned_by_disjoint_crate(file, cand)
            });
            return rel_hits.into_iter().map(|f| (f, Vec::new())).collect();
        }
        if let Some(tail) = path.strip_prefix("self::") {
            let segs: Vec<&str> = tail.split("::").collect();
            let spent_super = self
                .rust_site_scope
                .get(file)
                .map_or(0, |s| s.absorbed_super_at(site.pos));
            let effective_len = inline_chain.len().saturating_sub(spent_super);
            let effective_chain = &inline_chain[..effective_len];
            if !effective_chain.is_empty() {
                let scoped_hits: Vec<(String, Vec<String>)> = self
                    .rust_module_graph
                    .resolve_self_path_from(file, effective_chain, &segs)
                    .into_iter()
                    .filter(|(f, _)| self.file_symbols.contains_key(f))
                    .collect();
                if !scoped_hits.is_empty() {
                    return scoped_hits;
                }
                if let Some(scope) = self.rust_site_scope.get(file) {
                    let mut candidate_chain = effective_chain.to_vec();
                    candidate_chain.extend(segs.iter().map(|s| (*s).to_string()));
                    if scope.module_scope_for_chain(&candidate_chain).is_some() {
                        return vec![(file.to_string(), candidate_chain)];
                    }
                }
                return Vec::new();
            }
            let graph_hits: Vec<(String, Vec<String>)> = self
                .rust_module_graph
                .resolve_self_path(file, &segs)
                .into_iter()
                .filter(|(f, _)| self.file_symbols.contains_key(f))
                .collect();
            if !graph_hits.is_empty() {
                return graph_hits;
            }
            if let Some(scope) = self.rust_site_scope.get(file) {
                let root_chain: Vec<String> = segs.iter().map(|s| (*s).to_string()).collect();
                if scope.module_scope_for_chain(&root_chain).is_some() {
                    return vec![(file.to_string(), root_chain)];
                }
            }
            let mut rel_hits = Vec::new();
            self.consider_module_rel(&mut rel_hits, &self.rust_call_base(file), tail);
            rel_hits.retain(|cand| {
                !self
                    .rust_module_graph
                    .is_owned_by_disjoint_crate(file, cand)
            });
            return rel_hits.into_iter().map(|f| (f, Vec::new())).collect();
        }
        if let Some(rest) = path.strip_prefix("super::") {
            let mut hops = 1usize;
            let mut tail = rest;
            while let Some(more) = tail.strip_prefix("super::") {
                hops += 1;
                tail = more;
            }
            let segs: Vec<&str> = if tail.is_empty() {
                Vec::new()
            } else {
                tail.split("::").collect()
            };
            let graph_hits: Vec<(String, Vec<String>)> = self
                .rust_module_graph
                .resolve_rel_path(file, hops, &segs)
                .into_iter()
                .filter(|(f, _)| self.file_symbols.contains_key(f))
                .collect();
            if !graph_hits.is_empty() {
                return graph_hits;
            }
            if self.rust_module_graph.crate_roots_of(file).is_empty() {
                let mut base = self.rust_call_base(file);
                for _ in 0..hops {
                    base = Self::parent_dir(&base);
                }
                let mut rel_hits = Vec::new();
                if tail.is_empty() {
                    self.consider_module_dir(&mut rel_hits, &base);
                } else {
                    self.consider_module_rel(&mut rel_hits, &base, tail);
                }
                return rel_hits.into_iter().map(|f| (f, Vec::new())).collect();
            }
            return Vec::new();
        }
        match self.rust_path_root(file, path) {
            RustPathRoot::Crate(src_root) => {
                let lib_file = self.rust_library_file(&src_root);
                if let Some((_, tail)) = path.split_once("::") {
                    let segs: Vec<&str> = tail.split("::").collect();
                    if let Some((f, inline)) = self
                        .rust_module_graph
                        .resolve_from_crate_root_file(&lib_file, &segs)
                        .filter(|(f, _)| self.file_symbols.contains_key(f))
                    {
                        return vec![(f, inline)];
                    }
                    let mut rel_hits = Vec::new();
                    self.consider_module_rel(&mut rel_hits, &src_root, tail);
                    if rel_hits.is_empty() {
                        let mut roots = Vec::new();
                        self.consider_indexed(&mut roots, lib_file);
                        rel_hits = self.rust_module_through_globs_from(file, site, &roots, tail);
                    }
                    return rel_hits.into_iter().map(|f| (f, Vec::new())).collect();
                } else {
                    let mut root_hits = Vec::new();
                    self.consider_indexed(&mut root_hits, lib_file);
                    if root_hits.is_empty() {
                        self.consider_indexed(&mut root_hits, Self::rel_join(&src_root, "main.rs"));
                    }
                    return root_hits.into_iter().map(|f| (f, Vec::new())).collect();
                }
            }
            RustPathRoot::Child => {
                let graph_hits: Vec<(String, Vec<String>)> = self
                    .rust_module_graph
                    .resolve_self_path(file, &[path])
                    .into_iter()
                    .filter(|(f, _)| self.file_symbols.contains_key(f))
                    .collect();
                if !graph_hits.is_empty() {
                    return graph_hits;
                }
                let mut rel_hits = Vec::new();
                self.consider_module_rel(&mut rel_hits, &self.rust_call_base(file), path);
                return rel_hits.into_iter().map(|f| (f, Vec::new())).collect();
            }
            RustPathRoot::Keyword | RustPathRoot::Ambiguous | RustPathRoot::Unknown => {}
        }
        if let Some(scope) = self.rust_site_scope.get(file) {
            let mut candidate = inline_chain;
            candidate.extend(path.split("::").map(String::from));
            if scope.module_scope_for_chain(&candidate).is_some() {
                return vec![(file.to_string(), candidate)];
            }
        }
        Vec::new()
    }

    pub(super) fn rust_exact_module(&self, file: &str, path: &str) -> RustModulePlace {
        match self.rust_exact_module_target(file, path) {
            None => RustModulePlace::Absent,
            Some(Err(())) => RustModulePlace::Ambiguous,
            Some(Ok((target, inline))) if inline.is_empty() => RustModulePlace::Unique(target),
            Some(Ok(_)) => RustModulePlace::Absent,
        }
    }

    pub(super) fn rust_exact_module_target(
        &self,
        file: &str,
        path: &str,
    ) -> Option<Result<(String, Vec<String>), ()>> {
        self.rust_exact_module_target_from(file, super::rust_site_scope::Site::of(0), path)
    }

    pub(super) fn rust_exact_module_target_from(
        &self,
        file: &str,
        site: super::rust_site_scope::Site,
        path: &str,
    ) -> Option<Result<(String, Vec<String>), ()>> {
        if !self.rust_path_within_index(path) || !path.split("::").all(Self::is_plain_ident) {
            return None;
        }
        match self.rust_path_root(file, path) {
            RustPathRoot::Unknown => {
                if let Some(scope) = self.rust_site_scope.get(file) {
                    let mut candidate = scope.inline_chain_at(site.pos);
                    candidate.extend(path.split("::").map(String::from));
                    if scope.module_scope_for_chain(&candidate).is_some() {
                        return Some(Ok((file.to_string(), candidate)));
                    }
                }
                None
            }
            RustPathRoot::Ambiguous => Some(Err(())),
            RustPathRoot::Keyword | RustPathRoot::Crate(_) | RustPathRoot::Child => {
                let mut hits = self.rust_module_targets_from(file, site, path);
                hits.sort();
                hits.dedup();
                match hits.len() {
                    0 => None,
                    1 => Some(Ok(hits.remove(0))),
                    _ => Some(Err(())),
                }
            }
        }
    }

    pub(super) fn rust_type_kind(kind: SymbolKind) -> bool {
        matches!(
            kind,
            SymbolKind::Struct
                | SymbolKind::Enum
                | SymbolKind::Class
                | SymbolKind::Trait
                | SymbolKind::Interface
        )
    }

    pub(super) fn rust_module_resolution(
        caller: &str,
        target_file: &str,
        target_symbol: &str,
        path: &str,
    ) -> Resolution {
        if caller == target_file {
            Resolution::SameFile {
                target_symbol: target_symbol.to_string(),
                target_file: target_file.to_string(),
            }
        } else {
            Resolution::ImportScoped {
                target_symbol: target_symbol.to_string(),
                target_file: target_file.to_string(),
                imported_from: path.to_string(),
            }
        }
    }

    /// A Rust call whose receiver is a module path: `crate::work::helper()`,
    /// `super::helper()`, `other_crate::Resolver::resolve_all()`.
    ///
    /// Two shapes, and the first one wins so they cannot both fire. The whole
    /// receiver is a module and the callee is a free function in that file, or
    /// the receiver's last segment is a type declared in the module the prefix
    /// names and the callee is a method of that type in that file. Either
    /// shape binds only when exactly one indexed file is the module. A second
    /// file, a second method, or a prefix that had to be popped is no target.
    ///
    /// A receiver with no `::` left — `dc_glob::matches()` reduces to `dc_glob`
    /// — is syntactically indistinguishable from a value, so it is a path only
    /// when the caller has established `bare_root_is_free` (no local, no import
    /// of that name) and the name is an indexed crate. A bare child module is
    /// not taken here: `mod work;` already binds `work` through its import.
    ///
    /// A crate root that states `pub use index::build_index;` declares nothing
    /// itself, so both shapes follow the root's re-export to the declaring
    /// file — the statement says where the name comes from.
    pub(super) fn rust_qualified_call(
        &self,
        file: &str,
        receiver: &str,
        callee: &str,
        bare_root_is_free: bool,
        site: super::rust_site_scope::Site,
        allow_unannotated_private: bool,
    ) -> Option<Resolution> {
        use super::rust_site_scope::RustVisResult;
        if !Self::is_plain_ident(callee) {
            return None;
        }
        let check_vis = |target_file: &str, target_symbol: &str| {
            if allow_unannotated_private {
                self.rust_path_value_ref_visible_at(
                    LangFamily::Rust,
                    file,
                    site,
                    target_file,
                    target_symbol,
                )
            } else {
                self.rust_item_visible_at(LangFamily::Rust, file, site, target_file, target_symbol)
            }
        };
        let allowed_kind = |kind: Option<SymbolKind>| {
            matches!(kind, Some(SymbolKind::Function | SymbolKind::Struct))
                || (allow_unannotated_private
                    && matches!(
                        kind,
                        Some(SymbolKind::Variable | SymbolKind::Enum | SymbolKind::Trait)
                    ))
        };
        if self.rust_interim_files.contains_key(file)
            && (bare_root_is_free || !Self::is_plain_ident(receiver))
            && self.names_inline_modules_only(file, receiver)
        {
            if !allowed_kind(self.symbol_kind_in(file, callee))
                || !self.declared_at_file_level(file, callee)
            {
                return None;
            }
            let target_symbol = self.qualified_for(file, callee);
            if let RustVisResult::Hidden { reason } = check_vis(file, &target_symbol) {
                return Some(Resolution::Unresolved { reason });
            }
            return Some(Resolution::SameFile {
                target_symbol,
                target_file: file.to_string(),
            });
        }
        let bare_crate = bare_root_is_free
            && Self::is_plain_ident(receiver)
            && matches!(self.rust_path_root(file, receiver), RustPathRoot::Crate(_));
        let bare_inline = bare_root_is_free
            && Self::is_plain_ident(receiver)
            && self.rust_site_scope.get(file).is_some_and(|s| {
                let mut chain = s.inline_chain_at(site.pos);
                chain.push(receiver.to_string());
                s.module_scope_for_chain(&chain).is_some()
            });
        if !Self::receiver_is_module_path(receiver)
            && !matches!(receiver, "crate" | "self" | "super")
            && !bare_crate
            && !bare_inline
        {
            return None;
        }
        match self.rust_exact_module_target_from(file, site, receiver) {
            Some(Err(())) => return None,
            Some(Ok((module_file, inline_chain))) => {
                if !inline_chain.is_empty() {
                    let scope = self.rust_site_scope.get(&module_file)?;
                    let target_scope_id = scope.module_scope_for_chain(&inline_chain)?;
                    if let Some((decl_symbol, kind)) =
                        self.rust_symbol_in_scope(&module_file, target_scope_id, callee)
                    {
                        if !allowed_kind(Some(kind)) {
                            return None;
                        }
                        if let RustVisResult::Hidden { reason } =
                            check_vis(&module_file, &decl_symbol)
                        {
                            return Some(Resolution::Unresolved { reason });
                        }
                        return Some(Self::rust_module_resolution(
                            file,
                            &module_file,
                            &decl_symbol,
                            receiver,
                        ));
                    }
                    if let Some(origin) = self
                        .rust_item_origin(&module_file, target_scope_id, callee, &|kind| {
                            allowed_kind(Some(kind))
                        })
                        .one()
                    {
                        let (target_file, target_name) = origin;
                        let target_symbol = self.qualified_for(&target_file, &target_name);
                        if let RustVisResult::Hidden { reason } =
                            check_vis(&target_file, &target_symbol)
                        {
                            return Some(Resolution::Unresolved { reason });
                        }
                        return Some(Self::rust_module_resolution(
                            file,
                            &target_file,
                            &target_symbol,
                            receiver,
                        ));
                    }
                    return None;
                }
                let (mut decl_file, mut decl_name) =
                    self.declaring_site_from(LangFamily::Rust, file, site, &module_file, callee);
                if decl_file == module_file && !self.rust_declared_file_level(&module_file, callee)
                {
                    if let Some(reason) =
                        self.rust_restricted_hidden_reason(file, site, &module_file, callee)
                    {
                        return Some(Resolution::Unresolved { reason });
                    }
                    if let Some((barrel_file, barrel_name)) =
                        self.rust_import_through_barrel(file, &module_file, callee)
                    {
                        decl_file = barrel_file;
                        decl_name = barrel_name;
                    } else if self
                        .rust_site_scope
                        .get(&module_file)
                        .is_some_and(|s| s.is_known())
                    {
                        return None;
                    }
                }
                let (target_file, target_symbol) =
                    self.lookup_in_package(&decl_file, &decl_name)?;
                if !allowed_kind(self.rust_symbol_kind_at(&target_file, &decl_name, 0)) {
                    return None;
                }
                if let RustVisResult::Hidden { reason } = check_vis(&target_file, &target_symbol) {
                    return Some(Resolution::Unresolved { reason });
                }
                return Some(Self::rust_module_resolution(
                    file,
                    &target_file,
                    &target_symbol,
                    receiver,
                ));
            }
            None => {}
        }
        let (module_path, type_name) = receiver.rsplit_once("::")?;
        if !Self::is_plain_ident(type_name) {
            return None;
        }
        let (module_file, inline_chain) =
            match self.rust_exact_module_target_from(file, site, module_path) {
                Some(Ok(hit)) => hit,
                _ => return None,
            };
        let home = if !inline_chain.is_empty() {
            let scope = self.rust_site_scope.get(&module_file)?;
            let target_scope_id = scope.module_scope_for_chain(&inline_chain)?;
            if self
                .rust_symbol_in_scope(&module_file, target_scope_id, type_name)
                .is_some_and(|(_, kind)| Self::rust_type_kind(kind))
            {
                (module_file, type_name.to_string())
            } else {
                self.rust_item_origin(
                    &module_file,
                    target_scope_id,
                    type_name,
                    &Self::rust_type_kind,
                )
                .one()?
            }
        } else {
            let (type_file, type_name_resolved) =
                self.declaring_site_from(LangFamily::Rust, file, site, &module_file, type_name);
            if type_file == module_file && !self.rust_declared_file_level(&module_file, type_name) {
                if let Some(reason) =
                    self.rust_restricted_hidden_reason(file, site, &module_file, type_name)
                {
                    return Some(Resolution::Unresolved { reason });
                }
                self.rust_import_through_barrel(file, &module_file, type_name)
                    .filter(|(f, n)| {
                        self.rust_symbol_kind_at(f, n, 0)
                            .is_some_and(Self::rust_type_kind)
                    })?
            } else {
                if !self
                    .rust_symbol_kind_at(&type_file, &type_name_resolved, 0)
                    .is_some_and(Self::rust_type_kind)
                {
                    return None;
                }
                (type_file, type_name_resolved)
            }
        };
        let hits =
            self.type_methods
                .get(&(LangFamily::Rust, home.1.clone(), callee.to_string()))?;
        let (target_file, target_symbol) = if self.rung_enabled(super::RUST_TYPE_PATH_RUNG) {
            let site_scope_id = self
                .rust_site_scope
                .get(file)
                .map_or(0, |s| s.scope_at(site.pos));
            match self.rust_pick_method(&home, hits, callee, file, site_scope_id) {
                super::rust_site_scope::RustPick::One(only) => only,
                super::rust_site_scope::RustPick::None => return None,
                super::rust_site_scope::RustPick::Abstain(reason) => {
                    return Some(Resolution::Unresolved { reason });
                }
            }
        } else {
            let mut matched: Vec<&(String, String)> =
                hits.iter().filter(|(path, _)| path == &home.0).collect();
            matched.sort();
            matched.dedup();
            let (tf, ts) = Self::one_cfg_identity(&matched)?;
            (tf.clone(), ts.clone())
        };
        if let RustVisResult::Hidden { reason } = self.rust_home_and_member_visible_at(
            file,
            site,
            &home.0,
            &home.1,
            &target_file,
            &target_symbol,
        ) {
            return Some(Resolution::Unresolved { reason });
        }
        Some(Resolution::ReceiverType {
            target_symbol,
            target_file,
            receiver_type: home.1,
        })
    }

    /// Whether every segment of the Rust path `receiver` (a leading `self::`
    /// allowed) is an inline module `file` declares.
    pub(super) fn names_inline_modules_only(&self, file: &str, receiver: &str) -> bool {
        let Some(modules) = self.rust_inline_modules.get(file) else {
            return false;
        };
        let path = receiver.trim_prefix("self::");
        !path.is_empty()
            && path
                .split("::")
                .all(|segment| Self::is_plain_ident(segment) && modules.contains(segment))
    }

    /// The file and name that actually declare `name` as `file` exposes it.
    ///
    /// `file` itself when it declares the name; otherwise the terminal of the
    /// re-export `file` states for it (`pub use index::build_index;`), which
    /// `compute_reexport_chains` has already followed through nested barrels
    /// and refused for a cycle. With neither, `file` and `name` unchanged, so a
    /// caller's own lookup fails exactly as it did before.
    pub(super) fn declaring_site(&self, file: &str, name: &str) -> (String, String) {
        self.declaring_site_from(
            LangFamily::JsTs,
            "",
            super::rust_site_scope::Site::of(0),
            file,
            name,
        )
    }

    pub(super) fn declaring_site_from(
        &self,
        family: LangFamily,
        caller_file: &str,
        caller_site: super::rust_site_scope::Site,
        file: &str,
        name: &str,
    ) -> (String, String) {
        let declared_here = if family == LangFamily::Rust {
            self.rust_declared_file_level(file, name)
        } else {
            self.symbol_kind_in(file, name).is_some()
        };
        if !declared_here {
            if let Some((terminal_file, terminal_name)) = self
                .reexport_chains
                .get(&format!("{file}::{name}"))
                .and_then(|terminal| terminal.rsplit_once("::"))
            {
                return (terminal_file.to_string(), terminal_name.to_string());
            }
            if family == LangFamily::Rust {
                if let Some((terminal_file, terminal_name)) =
                    self.rust_restricted_terminal_at(caller_file, caller_site, file, name)
                {
                    return (terminal_file, terminal_name);
                }
            }
        }
        (file.to_string(), name.to_string())
    }
}
