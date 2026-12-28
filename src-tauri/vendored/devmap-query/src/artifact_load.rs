//! What the consumer artifacts read of a stored extraction, and one load of it.
//!
//! `repo_map.json`, `code_graph.json` and the agent guides read symbols, routes,
//! wiring and coverage. The rest of a stored document — calls, references,
//! imports, literals, clone blocks, the per-language scope facts — is most of
//! its bytes, and holding it for every file was a gigabyte of a manifest run on
//! a 3,500-file repository.

use anyhow::Context;
use devmap_analyze::model::AnalysisSummary;
use devmap_extract::model::{
    ExtractedExport, ExtractedRoute, ExtractedSymbol, Extraction, ExtractionEngine, ParseOutcome,
    TextRange, WiringAnnotation,
};
use devmap_resolve::ResolvedEdge;
use serde::Deserialize;

/// The fields of an [`Extraction`] the artifact writers read. Everything else in
/// the document is stepped over by the deserializer, never allocated.
#[derive(Deserialize)]
struct ArtifactExtraction {
    file_path: String,
    language: String,
    content_hash: u64,
    #[serde(default = "legacy_engine")]
    engine: ExtractionEngine,
    parse_outcome: ParseOutcome,
    symbols: Vec<ExtractedSymbol>,
    #[serde(default)]
    exports: Vec<ExtractedExport>,
    #[serde(default)]
    diagnostics: Vec<String>,
    #[serde(default)]
    routes: Vec<ExtractedRoute>,
    #[serde(default)]
    wiring: Vec<WiringAnnotation>,
    #[serde(default)]
    decl_gaps: Vec<TextRange>,
}

/// `Extraction::engine`'s own default, for a document that predates the field.
fn legacy_engine() -> ExtractionEngine {
    ExtractionEngine::Unavailable {
        requested_language: "legacy-cache".to_string(),
    }
}

impl From<ArtifactExtraction> for Extraction {
    /// Every field is written out, with no `..`: a field added to [`Extraction`]
    /// stops this compiling until somebody decides whether an artifact reads it.
    fn from(file: ArtifactExtraction) -> Self {
        Extraction {
            file_path: file.file_path,
            language: file.language,
            content_hash: file.content_hash,
            engine: file.engine,
            parse_outcome: file.parse_outcome,
            symbols: file.symbols,
            imports: Vec::new(),
            calls: Vec::new(),
            exports: file.exports,
            references: Vec::new(),
            diagnostics: file.diagnostics,
            routes: file.routes,
            wiring: file.wiring,
            go_package: None,
            jvm_package: None,
            scope_receivers: Vec::new(),
            kotlin_lambda_spans: Vec::new(),
            kotlin_fn_facts: Vec::new(),
            kotlin_call_type_args: Vec::new(),
            cpp_template_fn_facts: Vec::new(),
            cpp_call_type_args: Vec::new(),
            svelte_store_payloads: Vec::new(),
            swift_type_aliases: Vec::new(),
            go_build_constrained: false,
            go_interface_methods: Vec::new(),
            go_method_params: Vec::new(),
            go_member_names: None,
            go_facts: None,
            scope_locals: Vec::new(),
            rust_inline_modules: Vec::new(),
            rust_scope_facts: None,
            rust_deref_targets: Vec::new(),
            rust_blanket_impl_params: Vec::new(),
            rust_implicit_calls: Vec::new(),
            rust_try_conversions: Vec::new(),
            local_bindings: Vec::new(),
            source_code: None,
            literals: Vec::new(),
            js_objects: Vec::new(),
            structural_shapes: Vec::new(),
            jvm_decls: Vec::new(),
            package_scopes: Vec::new(),
            local_extents: Vec::new(),
            decl_gaps: file.decl_gaps,
            recovered_decl_ranges: Vec::new(),
            dynamic_dispatch: Vec::new(),
            tu_private_statics: Vec::new(),
            java_facts: None,
            cpp_usings: Vec::new(),
            cpp_namespace_scopes: Vec::new(),
            cpp_using_extracted: false,
            csharp_usings: Vec::new(),
            csharp_namespace_scopes: Vec::new(),
            csharp_using_extracted: false,
            py_facts: None,
            csharp_project_root: None,
            php_uses: Vec::new(),
            php_namespace_scopes: Vec::new(),
            clone_blocks: Vec::new(),
            process_invocations: Vec::new(),
            go_binary_hints: Vec::new(),
            embedded_assets: Vec::new(),
            http_client_calls: Vec::new(),
        }
    }
}

/// Everything an artifact is rendered from, for the store's latest generation.
pub(crate) struct ArtifactInputs {
    /// Slim: only what [`ArtifactExtraction`] declares is filled in.
    pub extractions: Vec<Extraction>,
    pub analysis: AnalysisSummary,
    pub edges: Vec<ResolvedEdge>,
    pub package_manifests: devmap_extract::PackageManifestSet,
}

/// Load the inputs, or `None` when `stop` said so. `artifact` names what could
/// not be written when the store holds no generation.
pub(crate) fn load_artifact_inputs(
    store: &devmap_store::Store,
    artifact: &str,
    stop: &mut dyn FnMut() -> bool,
) -> anyhow::Result<Option<ArtifactInputs>> {
    let Some(extractions) = load_artifact_extractions(store, stop)? else {
        return Ok(None);
    };
    let analysis = store
        .latest_analysis()?
        .with_context(|| format!("{artifact} unavailable: build a persisted generation first"))?;
    let edges = store
        .latest_edges(0.0)?
        .into_iter()
        .map(crate::resolved_edge_from_stored)
        .collect::<anyhow::Result<Vec<_>>>()?;
    let package_manifests = store.latest_package_manifests()?;
    Ok(Some(ArtifactInputs {
        extractions,
        analysis,
        edges,
        package_manifests,
    }))
}

fn load_artifact_extractions(
    store: &devmap_store::Store,
    stop: &mut dyn FnMut() -> bool,
) -> anyhow::Result<Option<Vec<Extraction>>> {
    Ok(store
        .latest_extractions_as_until::<ArtifactExtraction>(stop)?
        .map(|files| files.into_iter().map(Extraction::from).collect()))
}

#[cfg(all(test, feature = "parse"))]
mod tests {
    use super::*;
    use crate::artifacts::test_support::{freshness, tmp_scratch_dir};
    use std::path::{Path, PathBuf};

    /// One file for each kind of fact an artifact reads out of an extraction.
    const FILES: &[(&str, &str)] = &[
        (
            "app.py",
            "from fastapi import Depends, FastAPI\nfrom util import helper\n\napp = FastAPI()\n\n\n\
             def auth():\n    return 1\n\n\n\
             @app.get(\"/api/users\", dependencies=[Depends(auth)])\ndef users():\n    return helper()\n\n\n\
             if __name__ == \"__main__\":\n    users()\n",
        ),
        (
            "util.py",
            "import importlib\n\n\ndef helper():\n    return importlib.import_module(\"plugin\")\n\n\n\
             def helper():\n    return 2\n",
        ),
        ("plugin.py", "def run():\n    return 3\n"),
        ("tests/test_util.py", "from util import helper\n\n\ndef test_helper():\n    assert helper()\n"),
        (
            "web/server.js",
            "const express = require('express');\nconst app = express();\nfunction guard(req, res, next) { next(); }\n\
             app.get('/items', guard, (req, res) => res.json([]));\nmodule.exports = { app };\n",
        ),
        ("web/index.ts", "export * from './model';\nexport { size } from './model';\n"),
        ("web/model.ts", "export interface Model { size: number }\nexport const size = (m: Model): number => m.size;\n"),
        (
            "web/Card.svelte",
            "<script lang=\"ts\">\n  let { title } = $props();\n  function shout() { return title; }\n</script>\n\
             {#snippet row(x)}\n  <b>{shout(}</b>\n{/snippet}\n{@render row(1)}\n",
        ),
        ("cmd/main.go", "package main\n\nimport \"fmt\"\n\nfunc main() {\n\tfmt.Println(add(1, 2))\n}\n\nfunc add(a, b int) int {\n\treturn a + b\n}\n"),
        ("src/lib.rs", "mod inner;\npub fn api() -> u32 {\n    inner::work()\n}\n"),
        ("src/inner.rs", "pub fn work() -> u32 {\n    1\n}\nfn unused( -> u32 {\n"),
        ("vendor/lib/x.c", "int vendored(void) { return 1; }\n"),
        ("schema.sql", "CREATE TABLE users (id INTEGER);\n"),
        ("deploy.sh", "#!/bin/sh\nrun() { echo hi; }\nrun\n"),
        ("README.md", "# Title\n\nSee [app](app.py).\n"),
        ("package.json", "{\"name\": \"web\", \"main\": \"web/server.js\", \"scripts\": {\"start\": \"node web/server.js\"}}\n"),
    ];

    fn store_of(root: &Path) -> devmap_store::Store {
        for (path, text) in FILES {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let store = devmap_store::Store::open(root.join("devmap.sqlite")).unwrap();
        let extractions = devmap_extract::extract_tree(root).unwrap();
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&extractions);
        let resolution = resolver.resolve_all(&extractions).unwrap();
        let analysis = devmap_analyze::analyze(&extractions, &resolution);
        store
            .save_generation_with_opts(
                &extractions,
                &resolution,
                &analysis,
                devmap_store::GenerationWriteOpts {
                    repo_root: Some(root.to_string_lossy().into_owned()),
                    ..Default::default()
                },
            )
            .unwrap();
        store
    }

    fn fixture(tag: &str) -> (PathBuf, devmap_store::Store) {
        let root = tmp_scratch_dir(tag).canonicalize().unwrap();
        let store = store_of(&root);
        (root, store)
    }

    fn rendered(extractions: &[Extraction], inputs: &ArtifactInputs, root: &Path) -> [String; 4] {
        let (_, map) = crate::manifest::generate_manifest_with_edges_and_packages(
            extractions,
            &inputs.analysis,
            freshness(),
            &inputs.edges,
            Some(root),
            None,
            Some(&inputs.package_manifests),
        );
        let (graph, compact) = crate::generate_code_graph_encodings(
            extractions,
            &inputs.analysis,
            &inputs.edges,
            &freshness(),
            root.to_str(),
            true,
        )
        .unwrap();
        let guide = crate::guides::agent_reference_text(
            &serde_json::from_str(&map).unwrap(),
            "m.json",
            "g.json",
            "s.sqlite",
        );
        [map, graph, compact.unwrap(), guide]
    }

    #[test]
    fn slim_inputs_render_what_whole_extractions_do() {
        let (root, store) = fixture("devmap-artifact-load");
        let whole = store.latest_extractions().unwrap();
        assert_eq!(whole.len(), FILES.len());
        let slim = load_artifact_inputs(&store, "manifest", &mut || false)
            .unwrap()
            .unwrap();
        assert!(slim.extractions.iter().all(|file| file.calls.is_empty()));

        // The fixture holds the facts it is meant to compare.
        let has = |what: &str, found: bool| assert!(found, "the fixture lost its {what}");
        has("route", whole.iter().any(|f| !f.routes.is_empty()));
        has(
            "middleware",
            whole
                .iter()
                .flat_map(|f| &f.routes)
                .any(|r| r.middleware.as_ref().is_some_and(|m| !m.is_empty())),
        );
        has(
            "partial parse",
            whole
                .iter()
                .any(|f| matches!(f.parse_outcome, ParseOutcome::Partial { .. })),
        );
        has("exports", whole.iter().any(|f| !f.exports.is_empty()));
        has("wiring", whole.iter().any(|f| !f.wiring.is_empty()));
        has("calls", whole.iter().any(|f| !f.calls.is_empty()));

        let expected = rendered(&whole, &slim, &root);
        let actual = rendered(&slim.extractions, &slim, &root);
        for (artifact, (want, got)) in ["repo_map", "code_graph", "compact graph", "guide"]
            .iter()
            .zip(expected.iter().zip(&actual))
        {
            assert!(want == got, "{artifact} differs:\n{want}\n---\n{got}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_stopped_load_is_none_and_a_store_without_a_generation_is_refused() {
        let (root, store) = fixture("devmap-artifact-load-stop");
        assert!(load_artifact_inputs(&store, "manifest", &mut || true)
            .unwrap()
            .is_none());
        let empty = devmap_store::Store::open(root.join("empty.sqlite")).unwrap();
        let error = load_artifact_inputs(&empty, "guides", &mut || false)
            .err()
            .expect("no generation")
            .to_string();
        assert!(error.starts_with("guides unavailable"), "{error}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
