//! Which *declaration* a TypeScript call chain's value has, not only its name.
//!
//! The receiver maps carry a type as a bare name. That is enough while one file
//! declares the name; with two (`ZodString` in zod's v3 and v4 trees) the
//! method lookup joined on the name and bound a v4 `z.string().regex()` to v3's
//! class at full confidence, because only the class had a method row. Here each
//! step keeps the file that declares the type, so a method is looked up on that
//! declaration and its own bases.

use std::collections::BTreeSet;

use devmap_extract::model::{LocalBinding, SymbolKind};

use super::{LangFamily, Resolver};

/// A type name and the file whose declaration it means.
type TypeDecl = (String, String);

/// What the declaration-aware lookup says about `chain.method()`.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum TsChainMember {
    /// The one declaration of the method on the receiver's type or its bases.
    Found { file: String, symbol: String },
    /// The receiver's type is known, and every method of this name the bare
    /// type name would reach is on another file's namesake.
    OnlyOnNamesake,
    /// Not a chain this can type, or a type name only one file declares: the
    /// name-keyed rungs answer.
    NotDecided,
}

impl Resolver {
    const TS_CHAIN_MAX_STEPS: usize = 32;
    const TS_BASE_MAX_DEPTH: usize = 8;

    /// Look `member` up on the declaration `receiver`'s value has. A property
    /// read (`fields`) asks for fields as well as methods.
    pub(super) fn ts_chain_member(
        &self,
        file: &str,
        scope: Option<&str>,
        receiver: &str,
        binding: Option<&LocalBinding>,
        member: &str,
        fields: bool,
    ) -> TsChainMember {
        let Some((name, declared_in)) = self.ts_value_decl(file, scope, receiver, binding, 0)
        else {
            return TsChainMember::NotDecided;
        };
        if self.ts_type_files(&name).len() < 2 {
            return TsChainMember::NotDecided;
        }
        if let Some((file, symbol)) = self.ts_member_on(&name, &declared_in, member, fields) {
            return TsChainMember::Found { file, symbol };
        }
        let hits = self.ts_members_named(&name, member, fields);
        let reached_by_name = !hits.is_empty() && hits.iter().all(|(hit, _)| *hit != declared_in);
        if reached_by_name {
            TsChainMember::OnlyOnNamesake
        } else {
            TsChainMember::NotDecided
        }
    }

    /// Every member of this name on any type of this name, in any file.
    fn ts_members_named(&self, name: &str, member: &str, fields: bool) -> Vec<&TypeDecl> {
        let key = (LangFamily::JsTs, name.to_string(), member.to_string());
        let methods = self.type_methods.get(&key).into_iter().flatten();
        let fields = fields.then(|| self.type_fields.get(&key)).flatten();
        methods.chain(fields.into_iter().flatten()).collect()
    }

    /// The files declaring a class or interface called `name`.
    fn ts_type_files(&self, name: &str) -> BTreeSet<&str> {
        self.symbol_index
            .get(name)
            .into_iter()
            .flatten()
            .filter(|(_, kind, family, _)| {
                *family == LangFamily::JsTs
                    && matches!(kind, SymbolKind::Class | SymbolKind::Interface)
            })
            .map(|(path, ..)| path.as_str())
            .collect()
    }

    /// The declaration the type name `written` means in `file`: the one an
    /// import binds, followed through re-exports, else its own. A module cannot
    /// both import and declare a top-level name, so a nested class of the
    /// imported name does not take the import's place.
    fn ts_type_decl(&self, file: &str, written: &str) -> Option<TypeDecl> {
        let imported = self
            .import_bindings
            .get(file)
            .and_then(|bindings| bindings.get(written));
        let Some((target, original)) = imported else {
            return (!self.names_a_non_local_import(file, written)
                && self.ts_type_files(written).contains(file))
            .then(|| (written.to_string(), file.to_string()));
        };
        let name = match original.as_str() {
            "" | "*" => return None,
            "default" => written,
            original => original,
        };
        if self.ts_type_files(name).contains(target.as_str()) {
            return Some((name.to_string(), target.clone()));
        }
        let (declared_in, symbol) = self.ts_export_graph_resolve_member(target, name)?;
        let name = symbol.rsplit(['.', ':']).next()?.to_string();
        self.ts_type_files(&name)
            .contains(declared_in.as_str())
            .then_some((name, declared_in))
    }

    /// The type a function or method declared in `callee_file` returns.
    /// `this` is the receiver's own declaration.
    fn ts_return_decl(
        &self,
        callee_file: &str,
        callee: &str,
        this: Option<&TypeDecl>,
    ) -> Option<TypeDecl> {
        let written = self
            .return_types
            .get(&(callee_file.to_string(), callee.to_string()))?
            .trim();
        if written == "this" {
            return this.cloned();
        }
        let name = self.ts_admissible_nominal_return_type(written, None)?;
        self.ts_type_decl(callee_file, &name)
    }

    /// The declaration of the value `receiver` names: a chain rooted in a
    /// namespace import, a factory or `this`, or a local bound to such a chain.
    fn ts_value_decl(
        &self,
        file: &str,
        scope: Option<&str>,
        receiver: &str,
        binding: Option<&LocalBinding>,
        depth: usize,
    ) -> Option<TypeDecl> {
        if depth > 1 {
            return None;
        }
        let mut segments: Vec<(&str, bool)> = Vec::new();
        for raw in receiver.split('.') {
            let (name, is_call) = match Self::called_receiver(raw) {
                Some(callee) => (callee, true),
                None => (raw, false),
            };
            if !Self::is_plain_ident(name) || segments.len() >= Self::TS_CHAIN_MAX_STEPS {
                return None;
            }
            segments.push((name, is_call));
        }
        let (root, _) = *segments.first()?;
        let local = binding.filter(|local| local.name == root);
        let (mut current, next) = if Self::receiver_is_self(root) {
            let owner = self.declaring_type_of(file, scope?)?;
            (self.ts_type_decl(file, owner)?, 1)
        } else if let Some(local) = local {
            // A written type outranks the initializer, and is read here.
            let decl = match (local.declared_type.as_deref(), local.initializer.as_deref()) {
                (Some(written), _) => {
                    let name = self.ts_admissible_nominal_return_type(written, None)?;
                    self.ts_type_decl(file, &name)?
                }
                (None, Some(shape)) if shape.contains('.') => self.ts_value_decl(
                    file,
                    local.scope.as_deref().or(scope),
                    shape,
                    None,
                    depth + 1,
                )?,
                _ => return None,
            };
            (decl, 1)
        } else if scope.is_some_and(|at| self.scope_shadows(LangFamily::JsTs, file, at, root)) {
            return None;
        } else {
            self.ts_factory_decl(file, scope, &segments)?
        };
        for &(member, _) in &segments[next..] {
            let (member_file, symbol) = self.ts_member_on(&current.0, &current.1, member, false)?;
            current = self.ts_return_decl(&member_file, &symbol, Some(&current))?;
        }
        Some(current)
    }

    /// The return type of the factory a chain starts with (`z.string()`,
    /// `z.core.string()`, `string()`), and the index of the step after it.
    fn ts_factory_decl(
        &self,
        file: &str,
        scope: Option<&str>,
        segments: &[(&str, bool)],
    ) -> Option<(TypeDecl, usize)> {
        for at in 1..segments.len() {
            if segments[..at].iter().any(|(_, is_call)| *is_call) {
                break;
            }
            let namespace: Vec<&str> = segments[..at].iter().map(|(name, _)| *name).collect();
            if let Some((callee_file, callee)) = self.ts_export_graph_resolve_receiver_member(
                file,
                scope,
                &namespace.join("."),
                segments[at].0,
            ) {
                return Some((self.ts_return_decl(&callee_file, &callee, None)?, at + 1));
            }
        }
        let (callee_file, callee) =
            self.resolve_factory_callee(LangFamily::JsTs, file, scope, segments[0].0)?;
        Some((self.ts_return_decl(&callee_file, &callee, None)?, 1))
    }

    /// The one declaration of `member` on the type `name` of `declared_in`, or
    /// on the nearest base that declares it. Two bases at one distance, or two
    /// symbols on one type, are no answer.
    fn ts_member_on(
        &self,
        name: &str,
        declared_in: &str,
        member: &str,
        fields: bool,
    ) -> Option<TypeDecl> {
        let mut visited: BTreeSet<TypeDecl> = BTreeSet::new();
        let mut frontier = vec![(name.to_string(), declared_in.to_string())];
        for _ in 0..Self::TS_BASE_MAX_DEPTH {
            let mut found: BTreeSet<TypeDecl> = BTreeSet::new();
            let mut next = Vec::new();
            for (name, file) in std::mem::take(&mut frontier) {
                if !visited.insert((name.clone(), file.clone())) {
                    continue;
                }
                found.extend(
                    self.ts_members_named(&name, member, fields)
                        .into_iter()
                        .filter(|(hit, _)| *hit == file)
                        .cloned(),
                );
                // `supertypes` joins namesakes' bases under one name; the ones
                // this file cannot name are the other declaration's.
                next.extend(
                    self.supertypes
                        .get(&(LangFamily::JsTs, name))
                        .into_iter()
                        .flatten()
                        .filter_map(|base| {
                            let base = base.rsplit('.').next().unwrap_or(base);
                            self.ts_type_decl(&file, base)
                        }),
                );
            }
            if !found.is_empty() {
                let mut found = found.into_iter();
                let only = found.next()?;
                return found.next().is_none().then_some(only);
            }
            if next.is_empty() {
                return None;
            }
            frontier = next;
        }
        None
    }
}
