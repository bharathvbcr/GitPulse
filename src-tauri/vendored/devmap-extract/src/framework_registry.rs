//! Declarative manifest-driven file router and config plugin registry.
//!
//! Modern JS/TS meta-frameworks (Expo Router, Next.js, SvelteKit, Nuxt) load
//! route files by directory/filename convention and local config plugins from
//! manifest or config arrays without any static `import` statement pointing to
//! them. Without a manifest-driven model, file-level unwiredness peels live
//! route trees and plugin chains as dead code.
//!
//! This module preserves the pure `(path, source)` extraction contract:
//! every annotation is derived solely from the manifest or config file's own
//! path and source text, never from sibling files on disk or runtime execution.
//! Package-scoped route-root claims are encoded as [`WiringKind::ConfigEntryPoint`]
//! annotations carrying [`FRAMEWORK_ROUTE_ROOT_TARGET_PREFIX`], and local config
//! plugins are emitted as normalized [`WiringKind::DynamicImport`] forms.
//! `devmap-analyze` resolves the route-root claims against the corpus using
//! nearest-manifest directory scoping.

use crate::model::{WiringAnnotation, WiringKind};

/// Prefix of a [`WiringKind::ConfigEntryPoint`] target that declares a
/// package-scoped framework route root rather than a `file::symbol` entry point.
///
/// Format:
/// `framework-route-root:<framework_id>|<package_dir>|<route_root>|<convention>|<custom>`
///
/// Because no symbol's `qualified_name` begins with this prefix, symbol-level
/// liveness ignores it completely — leaving uncalled internal helpers inside
/// route files subject to dead-symbol checks while `unwired.rs` exempts the
/// route file itself at the file level.
pub const FRAMEWORK_ROUTE_ROOT_TARGET_PREFIX: &str = "framework-route-root:";

/// Filename convention enforced inside a framework's route root directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RouteConvention {
    /// Any JS/TS/Vue/Svelte/Astro source file under the route root directory.
    AnySourceFile,
    /// Next.js App Router special convention filenames (`page`, `layout`,
    /// `route`, `loading`, `error`, `not-found`, `template`, `default`,
    /// `global-error`, `middleware`) under `app/` or `src/app/`.
    NextAppRouter,
    /// Next.js root middleware file (`middleware.{ts,tsx,js,jsx,mjs,cjs,mts,cts}`
    /// or `src/middleware.*`).
    NextMiddleware,
    /// SvelteKit `+` route files (`+page`, `+layout`, `+server`, `+error`,
    /// including `.server` and `@group` variants) under `src/routes/`.
    SvelteKitRoutes,
    /// SvelteKit hooks files (`src/hooks.client.{ts,js}` and
    /// `src/hooks.server.{ts,js}`).
    SvelteKitHooks,
}

impl RouteConvention {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AnySourceFile => "any",
            Self::NextAppRouter => "next-app-router",
            Self::NextMiddleware => "next-middleware",
            Self::SvelteKitRoutes => "sveltekit-routes",
            Self::SvelteKitHooks => "sveltekit-hooks",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "any" => Some(Self::AnySourceFile),
            "next-app-router" => Some(Self::NextAppRouter),
            "next-middleware" => Some(Self::NextMiddleware),
            "sveltekit-routes" => Some(Self::SvelteKitRoutes),
            "sveltekit-hooks" => Some(Self::SvelteKitHooks),
            _ => None,
        }
    }
}

/// One default route root belonging to a framework descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteRootSpec {
    /// Directory relative to the package root (empty string `""` for package root).
    pub dir: &'static str,
    pub convention: RouteConvention,
}

/// How a `package.json` activates a framework descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageJsonSignal {
    /// Exact `"main": "<value>"` field in `package.json`.
    MainEquals(&'static str),
    /// Presence of `"<package>"` in `dependencies`, `devDependencies`, or `peerDependencies`.
    Dependency(&'static str),
}

/// How a framework config file activates a framework descriptor and/or declares plugins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigActivation {
    /// Presence of the config file activates the framework's default route roots.
    Presence,
    /// Config file activates the framework only when its `plugins` array contains
    /// the named plugin (e.g. `"expo-router"`), optionally overriding `root`.
    PluginPresence { plugin_name: &'static str },
}

/// Declarative descriptor for a file-based router / config-plugin framework.
///
/// Adding a new framework requires adding one entry to [`FRAMEWORK_REGISTRY`];
/// no directory-scoping or peeling logic needs to be duplicated in `devmap-analyze`.
#[derive(Debug, Clone, Copy)]
pub struct FrameworkDescriptor {
    pub id: &'static str,
    pub display_name: &'static str,
    pub package_json_signal: PackageJsonSignal,
    pub config_basenames: &'static [&'static str],
    pub config_activation: ConfigActivation,
    pub default_route_roots: &'static [RouteRootSpec],
    /// Array property keys in JS/TS/JSON config files that may hold local relative
    /// plugin/module paths (e.g. `plugins`, `modules`).
    pub plugin_array_keys: &'static [&'static str],
}

/// Parsed package-scoped framework route-root claim decoded from a
/// [`WiringKind::ConfigEntryPoint`] annotation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRouteRootTarget<'a> {
    pub framework_id: &'a str,
    pub package_dir: &'a str,
    pub route_root: &'a str,
    pub convention: RouteConvention,
    pub is_custom_root: bool,
}

/// Declarative registry of supported file-based router frameworks.
pub const FRAMEWORK_REGISTRY: &[FrameworkDescriptor] = &[
    FrameworkDescriptor {
        id: "expo-router",
        display_name: "Expo Router",
        package_json_signal: PackageJsonSignal::MainEquals("expo-router/entry"),
        config_basenames: &[
            "app.json",
            "app.config.ts",
            "app.config.js",
            "app.config.mjs",
            "app.config.cjs",
        ],
        config_activation: ConfigActivation::PluginPresence {
            plugin_name: "expo-router",
        },
        default_route_roots: &[
            RouteRootSpec {
                dir: "app",
                convention: RouteConvention::AnySourceFile,
            },
            RouteRootSpec {
                dir: "src/app",
                convention: RouteConvention::AnySourceFile,
            },
        ],
        plugin_array_keys: &["plugins"],
    },
    FrameworkDescriptor {
        id: "nextjs",
        display_name: "Next.js",
        package_json_signal: PackageJsonSignal::Dependency("next"),
        config_basenames: &[
            "next.config.js",
            "next.config.mjs",
            "next.config.ts",
            "next.config.cjs",
        ],
        config_activation: ConfigActivation::Presence,
        default_route_roots: &[
            RouteRootSpec {
                dir: "pages",
                convention: RouteConvention::AnySourceFile,
            },
            RouteRootSpec {
                dir: "src/pages",
                convention: RouteConvention::AnySourceFile,
            },
            RouteRootSpec {
                dir: "app",
                convention: RouteConvention::NextAppRouter,
            },
            RouteRootSpec {
                dir: "src/app",
                convention: RouteConvention::NextAppRouter,
            },
            RouteRootSpec {
                dir: "",
                convention: RouteConvention::NextMiddleware,
            },
        ],
        plugin_array_keys: &[],
    },
    FrameworkDescriptor {
        id: "sveltekit",
        display_name: "SvelteKit",
        package_json_signal: PackageJsonSignal::Dependency("@sveltejs/kit"),
        config_basenames: &[
            "svelte.config.js",
            "svelte.config.ts",
            "svelte.config.mjs",
            "svelte.config.cjs",
        ],
        config_activation: ConfigActivation::Presence,
        default_route_roots: &[
            RouteRootSpec {
                dir: "src/routes",
                convention: RouteConvention::SvelteKitRoutes,
            },
            RouteRootSpec {
                dir: "src",
                convention: RouteConvention::SvelteKitHooks,
            },
        ],
        plugin_array_keys: &[],
    },
    FrameworkDescriptor {
        id: "nuxt",
        display_name: "Nuxt",
        package_json_signal: PackageJsonSignal::Dependency("nuxt"),
        config_basenames: &[
            "nuxt.config.ts",
            "nuxt.config.js",
            "nuxt.config.mjs",
            "nuxt.config.cjs",
        ],
        config_activation: ConfigActivation::Presence,
        default_route_roots: &[
            RouteRootSpec {
                dir: "pages",
                convention: RouteConvention::AnySourceFile,
            },
            RouteRootSpec {
                dir: "layouts",
                convention: RouteConvention::AnySourceFile,
            },
            RouteRootSpec {
                dir: "middleware",
                convention: RouteConvention::AnySourceFile,
            },
            RouteRootSpec {
                dir: "plugins",
                convention: RouteConvention::AnySourceFile,
            },
            RouteRootSpec {
                dir: "server/api",
                convention: RouteConvention::AnySourceFile,
            },
        ],
        plugin_array_keys: &["modules", "plugins"],
    },
];

/// Encode a package-scoped route-root target string for [`WiringKind::ConfigEntryPoint`].
pub fn encode_route_root_target(
    framework_id: &str,
    package_dir: &str,
    route_root: &str,
    convention: RouteConvention,
    is_custom_root: bool,
) -> String {
    let custom_flag = if is_custom_root { "custom" } else { "default" };
    format!(
        "{FRAMEWORK_ROUTE_ROOT_TARGET_PREFIX}{framework_id}|{package_dir}|{route_root}|{}|{custom_flag}",
        convention.as_str()
    )
}

/// Decode a [`WiringKind::ConfigEntryPoint`] target string produced by
/// [`encode_route_root_target`].
pub fn parse_route_root_target(target: &str) -> Option<ParsedRouteRootTarget<'_>> {
    let body = target.strip_prefix(FRAMEWORK_ROUTE_ROOT_TARGET_PREFIX)?;
    let mut parts = body.splitn(5, '|');
    let framework_id = parts.next()?;
    let package_dir = parts.next()?;
    let route_root = parts.next()?;
    let convention = RouteConvention::parse(parts.next()?)?;
    let is_custom_root = match parts.next()? {
        "custom" => true,
        "default" => false,
        _ => return None,
    };
    Some(ParsedRouteRootTarget {
        framework_id,
        package_dir,
        route_root,
        convention,
        is_custom_root,
    })
}

/// Whether `rel_path` (normalized, relative to the package root directory)
/// matches a framework route root `(route_root, convention)`.
pub fn matches_framework_route(
    route_root: &str,
    convention: RouteConvention,
    rel_path: &str,
) -> bool {
    let rel_path = rel_path.trim_start_matches('/');
    if rel_path.is_empty() {
        return false;
    }

    // Check directory containment first.
    let under_root = if route_root.is_empty() {
        rel_path
    } else {
        let Some(rest) = rel_path.strip_prefix(route_root) else {
            return false;
        };
        let Some(rest) = rest.strip_prefix('/') else {
            return false;
        };
        rest
    };

    if under_root.is_empty() {
        return false;
    }

    match convention {
        RouteConvention::AnySourceFile => is_route_source_file(under_root),
        RouteConvention::NextAppRouter => is_next_app_router_file(under_root),
        RouteConvention::NextMiddleware => is_next_middleware_file(under_root),
        RouteConvention::SvelteKitRoutes => is_sveltekit_route_file(under_root),
        RouteConvention::SvelteKitHooks => is_sveltekit_hooks_file(under_root),
    }
}

/// JS/TS/SFC extensions that file-based routers treat as route modules.
const ROUTE_SOURCE_EXTS: &[&str] = &[
    "ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts", "vue", "svelte", "astro",
];

const JS_TS_EXTS: &[&str] = &["ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts"];

const NEXT_APP_ROUTER_STEMS: &[&str] = &[
    "page",
    "layout",
    "route",
    "loading",
    "error",
    "not-found",
    "template",
    "default",
    "global-error",
    "middleware",
];

fn file_basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn split_stem_ext(filename: &str) -> Option<(&str, &str)> {
    let (stem, ext) = filename.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        return None;
    }
    Some((stem, ext))
}

fn is_route_source_file(under_root: &str) -> bool {
    let name = file_basename(under_root);
    if name.ends_with(".d.ts") {
        return false;
    }
    let Some((_, ext)) = split_stem_ext(name) else {
        return false;
    };
    ROUTE_SOURCE_EXTS.contains(&ext.to_ascii_lowercase().as_str())
}

fn is_next_app_router_file(under_root: &str) -> bool {
    let name = file_basename(under_root);
    if name.ends_with(".d.ts") {
        return false;
    }
    let Some((stem, ext)) = split_stem_ext(name) else {
        return false;
    };
    JS_TS_EXTS.contains(&ext.to_ascii_lowercase().as_str()) && NEXT_APP_ROUTER_STEMS.contains(&stem)
}

fn is_next_middleware_file(rel_path: &str) -> bool {
    let candidate = rel_path.strip_prefix("src/").unwrap_or(rel_path);
    if candidate.contains('/') {
        return false;
    }
    let Some((stem, ext)) = split_stem_ext(candidate) else {
        return false;
    };
    stem == "middleware" && JS_TS_EXTS.contains(&ext.to_ascii_lowercase().as_str())
}

fn is_sveltekit_route_file(under_root: &str) -> bool {
    let name = file_basename(under_root);
    if !name.starts_with('+') || name.ends_with(".d.ts") {
        return false;
    }
    let Some((stem, ext)) = split_stem_ext(name) else {
        return false;
    };
    let ext_lower = ext.to_ascii_lowercase();
    let is_script_ext = matches!(
        ext_lower.as_str(),
        "ts" | "js" | "mts" | "mjs" | "cts" | "cjs"
    );
    let is_svelte_ext = ext_lower == "svelte";
    if !is_script_ext && !is_svelte_ext {
        return false;
    }

    // Strip optional `@layout` group suffix on `+page` / `+layout` (e.g. `+page@root.svelte`).
    let base = stem.strip_suffix(".server").unwrap_or(stem);
    let has_server_suffix = stem.ends_with(".server");
    let head = base.split('@').next().unwrap_or(base);

    match head {
        "+page" | "+layout" => {
            if has_server_suffix {
                is_script_ext && !base.contains('@')
            } else {
                true
            }
        }
        "+server" => is_script_ext && !has_server_suffix && !base.contains('@'),
        "+error" => is_svelte_ext && !has_server_suffix && !base.contains('@'),
        _ => false,
    }
}

fn is_sveltekit_hooks_file(under_src: &str) -> bool {
    // Only direct children of `src/`: `hooks.client.{ts,js,...}` and `hooks.server.{ts,js,...}`.
    if under_src.contains('/') {
        return false;
    }
    let Some((stem, ext)) = split_stem_ext(under_src) else {
        return false;
    };
    let ext_lower = ext.to_ascii_lowercase();
    matches!(stem, "hooks.client" | "hooks.server")
        && matches!(
            ext_lower.as_str(),
            "ts" | "js" | "mts" | "mjs" | "cts" | "cjs"
        )
}

/// Extract package-scoped framework route-root [`WiringAnnotation`]s purely
/// from one manifest or config file's `(path, source)` pair.
pub fn extract_framework_route_annotations(path: &str, source: &str) -> Vec<WiringAnnotation> {
    let normalized = normalize_path(path);
    let basename = file_basename(&normalized);
    let package_dir = parent_dir(&normalized);
    let mut annotations = Vec::new();

    if basename == "package.json" {
        let Ok(json) = serde_json::from_str::<serde_json::Value>(source) else {
            return annotations;
        };
        for descriptor in FRAMEWORK_REGISTRY {
            let signal_desc = match descriptor.package_json_signal {
                PackageJsonSignal::MainEquals(expected) => {
                    let matched = json
                        .get("main")
                        .and_then(|v| v.as_str())
                        .is_some_and(|main| main.trim() == expected);
                    if matched {
                        Some(format!("\"main\": \"{expected}\""))
                    } else {
                        None
                    }
                }
                PackageJsonSignal::Dependency(dep) => {
                    if package_json_has_dep(&json, dep) {
                        Some(format!("dependency \"{dep}\""))
                    } else {
                        None
                    }
                }
            };
            if let Some(signal) = signal_desc {
                push_default_route_roots(
                    &mut annotations,
                    descriptor,
                    package_dir,
                    &normalized,
                    &signal,
                );
            }
        }
        return annotations;
    }

    for descriptor in FRAMEWORK_REGISTRY {
        if !descriptor.config_basenames.contains(&basename) {
            continue;
        }
        match descriptor.config_activation {
            ConfigActivation::Presence => {
                push_default_route_roots(
                    &mut annotations,
                    descriptor,
                    package_dir,
                    &normalized,
                    "config file",
                );
            }
            ConfigActivation::PluginPresence { plugin_name } => {
                let entries = extract_config_plugin_entries(basename, source, "plugins");
                let mut matched_custom_roots: Vec<String> = Vec::new();
                let mut matched_plugin = false;
                for entry in entries {
                    if entry.name == plugin_name {
                        matched_plugin = true;
                        if let Some(root) = entry.root_option {
                            if let Some(clean_root) = sanitize_custom_route_root(&root) {
                                matched_custom_roots.push(clean_root);
                            }
                        }
                    }
                }
                if matched_plugin {
                    if matched_custom_roots.is_empty() {
                        push_default_route_roots(
                            &mut annotations,
                            descriptor,
                            package_dir,
                            &normalized,
                            &format!("plugin \"{plugin_name}\""),
                        );
                    } else {
                        for custom_root in matched_custom_roots {
                            let details = format!(
                                "{} custom route root `{custom_root}/` activated by {normalized} (plugin \"{plugin_name}\")",
                                descriptor.display_name
                            );
                            annotations.push(WiringAnnotation {
                                kind: WiringKind::ConfigEntryPoint,
                                target_symbol: encode_route_root_target(
                                    descriptor.id,
                                    package_dir,
                                    &custom_root,
                                    RouteConvention::AnySourceFile,
                                    true,
                                ),
                                details,
                            });
                        }
                    }
                }
            }
        }
    }

    annotations
}

/// Extract local relative plugin/module specifiers (starting with `./` or `../`)
/// from static string literals in framework config files (`app.json`,
/// `app.config.*`, `nuxt.config.*`).
///
/// Fails open: dynamically computed values (identifiers, function calls,
/// template expressions with `${...}`, string concatenations) are skipped.
pub fn extract_framework_plugin_specs(path: &str, source: &str) -> Vec<String> {
    let normalized = normalize_path(path);
    let basename = file_basename(&normalized);
    let mut specs = Vec::new();

    for descriptor in FRAMEWORK_REGISTRY {
        if descriptor.plugin_array_keys.is_empty()
            || !descriptor.config_basenames.contains(&basename)
        {
            continue;
        }
        for &key in descriptor.plugin_array_keys {
            for entry in extract_config_plugin_entries(basename, source, key) {
                if is_relative_spec(&entry.name) {
                    specs.push(entry.name);
                }
            }
        }
    }

    specs.sort();
    specs.dedup();
    specs
}

fn push_default_route_roots(
    annotations: &mut Vec<WiringAnnotation>,
    descriptor: &FrameworkDescriptor,
    package_dir: &str,
    manifest_path: &str,
    signal: &str,
) {
    for root in descriptor.default_route_roots {
        let root_label = if root.dir.is_empty() {
            "<package-root>".to_string()
        } else {
            format!("{}/", root.dir)
        };
        let details = format!(
            "{} route root `{root_label}` ({}) activated by {manifest_path} ({signal})",
            descriptor.display_name,
            root.convention.as_str()
        );
        annotations.push(WiringAnnotation {
            kind: WiringKind::ConfigEntryPoint,
            target_symbol: encode_route_root_target(
                descriptor.id,
                package_dir,
                root.dir,
                root.convention,
                false,
            ),
            details,
        });
    }
}

fn package_json_has_dep(json: &serde_json::Value, dep: &str) -> bool {
    ["dependencies", "devDependencies", "peerDependencies"]
        .iter()
        .any(|section| {
            json.get(*section)
                .and_then(|obj| obj.as_object())
                .is_some_and(|map| map.contains_key(dep))
        })
}

fn normalize_path(path: &str) -> String {
    let mut normalized = path.replace('\\', "/");
    while let Some(rest) = normalized.strip_prefix("./") {
        normalized = rest.to_string();
    }
    normalized
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn is_relative_spec(spec: &str) -> bool {
    spec.starts_with("./") || spec.starts_with("../")
}

/// Normalize a custom route root option like `"./src/screens/"` into `"src/screens"`.
/// Returns `None` if empty or if it attempts to escape the package via `..`.
fn sanitize_custom_route_root(raw: &str) -> Option<String> {
    let normalized = raw.trim().replace('\\', "/");
    let mut parts = Vec::new();
    for seg in normalized.split('/') {
        match seg {
            "" | "." => {}
            ".." => return None,
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConfigPluginEntry {
    name: String,
    root_option: Option<String>,
}

fn extract_config_plugin_entries(
    basename: &str,
    source: &str,
    array_key: &str,
) -> Vec<ConfigPluginEntry> {
    if basename.ends_with(".json") {
        extract_json_plugin_entries(source, array_key)
    } else {
        extract_js_static_array_entries(source, array_key)
    }
}

fn extract_json_plugin_entries(source: &str, array_key: &str) -> Vec<ConfigPluginEntry> {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(source) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(arr) = json.get(array_key).and_then(|v| v.as_array()) {
        collect_json_plugin_array(arr, &mut out);
    }
    // Expo `app.json` conventionally nests config under `"expo": { "plugins": [...] }`.
    if let Some(arr) = json
        .get("expo")
        .and_then(|e| e.get(array_key))
        .and_then(|v| v.as_array())
    {
        collect_json_plugin_array(arr, &mut out);
    }
    out
}

fn collect_json_plugin_array(arr: &[serde_json::Value], out: &mut Vec<ConfigPluginEntry>) {
    for item in arr {
        match item {
            serde_json::Value::String(name) => {
                out.push(ConfigPluginEntry {
                    name: name.clone(),
                    root_option: None,
                });
            }
            serde_json::Value::Array(tuple) => {
                if let Some(name) = tuple.first().and_then(|v| v.as_str()) {
                    let root_option = tuple
                        .get(1)
                        .and_then(|v| v.as_object())
                        .and_then(|obj| obj.get("root"))
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    out.push(ConfigPluginEntry {
                        name: name.to_string(),
                        root_option,
                    });
                }
            }
            serde_json::Value::Object(obj) => {
                if let Some(src) = obj.get("src").and_then(|v| v.as_str()) {
                    out.push(ConfigPluginEntry {
                        name: src.to_string(),
                        root_option: None,
                    });
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Static JS/TS literal scanner for config arrays (`plugins: [...]`, `modules: [...]`).
//
// Deliberately pure Rust without tree-sitter so it works in `--no-default-features`
// builds and never executes JS. Only static string literals are accepted; any
// computed expression, identifier, template interpolation `${...}`, or binary
// concatenation fails open and is skipped.
// ---------------------------------------------------------------------------

fn extract_js_static_array_entries(source: &str, array_key: &str) -> Vec<ConfigPluginEntry> {
    let bytes = source.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();

    while i < bytes.len() {
        match bytes[i] {
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                i = skip_line_comment(bytes, i);
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i = skip_block_comment(bytes, i);
            }
            b'"' | b'\'' | b'`' => {
                let start = i;
                if let Some((lit, end)) = parse_js_string_literal(source, i) {
                    if lit == array_key {
                        if let Some(arr_start) = find_colon_then_bracket(bytes, end) {
                            if let Some((arr_body, arr_end)) =
                                slice_balanced_delim(source, arr_start, b'[', b']')
                            {
                                parse_js_plugin_array_body(arr_body, &mut out);
                                i = arr_end;
                                continue;
                            }
                        }
                    }
                    i = end;
                } else {
                    i = skip_any_quoted(bytes, start);
                }
            }
            b if is_js_ident_start(b) => {
                let prev_non_ws = prev_significant_byte(bytes, i);
                let start = i;
                while i < bytes.len() && is_js_ident_continue(bytes[i]) {
                    i += 1;
                }
                let ident = &source[start..i];
                // Do not match member access like `config.plugins`.
                if ident == array_key && prev_non_ws != Some(b'.') {
                    if let Some(arr_start) = find_colon_then_bracket(bytes, i) {
                        if let Some((arr_body, arr_end)) =
                            slice_balanced_delim(source, arr_start, b'[', b']')
                        {
                            parse_js_plugin_array_body(arr_body, &mut out);
                            i = arr_end;
                            continue;
                        }
                    }
                }
            }
            _ => i += 1,
        }
    }

    out
}

fn parse_js_plugin_array_body(body: &str, out: &mut Vec<ConfigPluginEntry>) {
    for raw_elem in split_top_level_commas(body) {
        let elem = trim_js_ws_and_comments(raw_elem);
        if elem.is_empty() {
            continue;
        }
        // Form 1: static string literal `"./plugins/with-nse"` or `"expo-router"`.
        if let Some(lit) = parse_exact_js_string_literal(elem) {
            out.push(ConfigPluginEntry {
                name: lit,
                root_option: None,
            });
            continue;
        }
        // Form 2: tuple `["./plugins/with-nse", { ... }]` or `["expo-router", { root: "./screens" }]`.
        if elem.starts_with('[') && elem.ends_with(']') {
            let inner = &elem[1..elem.len() - 1];
            let mut parts = split_top_level_commas(inner);
            let Some(first) = parts.next().map(trim_js_ws_and_comments) else {
                continue;
            };
            let Some(name) = parse_exact_js_string_literal(first) else {
                continue;
            };
            let root_option = parts
                .next()
                .map(trim_js_ws_and_comments)
                .and_then(|opts| extract_js_object_string_prop(opts, "root"));
            out.push(ConfigPluginEntry { name, root_option });
            continue;
        }
        // Form 3: object `{ src: "./plugins/auth", mode: "client" }` (Nuxt plugins).
        if elem.starts_with('{') && elem.ends_with('}') {
            if let Some(src) = extract_js_object_string_prop(elem, "src") {
                out.push(ConfigPluginEntry {
                    name: src,
                    root_option: None,
                });
            }
        }
    }
}

/// Extract a static string property `key: "value"` from a top-level JS object literal `{ ... }`.
fn extract_js_object_string_prop(obj_src: &str, key: &str) -> Option<String> {
    let trimmed = trim_js_ws_and_comments(obj_src);
    let inner = trimmed.strip_prefix('{')?.strip_suffix('}')?;
    for raw_entry in split_top_level_commas(inner) {
        let entry = trim_js_ws_and_comments(raw_entry);
        let bytes = entry.as_bytes();
        if bytes.is_empty() {
            continue;
        }
        let (prop_name, after_key) = if matches!(bytes[0], b'"' | b'\'' | b'`') {
            parse_js_string_literal(entry, 0)?
        } else if is_js_ident_start(bytes[0]) {
            let mut k = 0;
            while k < bytes.len() && is_js_ident_continue(bytes[k]) {
                k += 1;
            }
            (entry[..k].to_string(), k)
        } else {
            continue;
        };
        if prop_name != key {
            continue;
        }
        let rest = trim_js_ws_and_comments(&entry[after_key..]);
        let Some(val_src) = rest.strip_prefix(':') else {
            continue;
        };
        let val_src = trim_js_ws_and_comments(val_src);
        if let Some(val) = parse_exact_js_string_literal(val_src) {
            return Some(val);
        }
    }
    None
}

fn find_colon_then_bracket(bytes: &[u8], mut i: usize) -> Option<usize> {
    i = skip_ws_and_comments(bytes, i);
    if i >= bytes.len() || bytes[i] != b':' {
        return None;
    }
    i += 1;
    i = skip_ws_and_comments(bytes, i);
    if i < bytes.len() && bytes[i] == b'[' {
        Some(i)
    } else {
        None
    }
}

fn slice_balanced_delim(
    source: &str,
    open_idx: usize,
    open: u8,
    close: u8,
) -> Option<(&str, usize)> {
    let bytes = source.as_bytes();
    if bytes.get(open_idx) != Some(&open) {
        return None;
    }
    let mut depth = 0usize;
    let mut i = open_idx;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                i = skip_line_comment(bytes, i);
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i = skip_block_comment(bytes, i);
            }
            b'"' | b'\'' | b'`' => {
                i = skip_any_quoted(bytes, i);
            }
            b if b == open => {
                depth += 1;
                i += 1;
            }
            b if b == close => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some((&source[open_idx + 1..i], i + 1));
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

fn split_top_level_commas(source: &str) -> impl Iterator<Item = &str> {
    let bytes = source.as_bytes();
    let mut items = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut depth_brace = 0usize;
    let mut depth_bracket = 0usize;
    let mut depth_paren = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                i = skip_line_comment(bytes, i);
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i = skip_block_comment(bytes, i);
            }
            b'"' | b'\'' | b'`' => {
                i = skip_any_quoted(bytes, i);
            }
            b'{' => {
                depth_brace += 1;
                i += 1;
            }
            b'}' => {
                depth_brace = depth_brace.saturating_sub(1);
                i += 1;
            }
            b'[' => {
                depth_bracket += 1;
                i += 1;
            }
            b']' => {
                depth_bracket = depth_bracket.saturating_sub(1);
                i += 1;
            }
            b'(' => {
                depth_paren += 1;
                i += 1;
            }
            b')' => {
                depth_paren = depth_paren.saturating_sub(1);
                i += 1;
            }
            b',' if depth_brace == 0 && depth_bracket == 0 && depth_paren == 0 => {
                items.push(&source[start..i]);
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    if start <= source.len() {
        items.push(&source[start..]);
    }
    items.into_iter()
}

/// Parse a string literal that spans the entire trimmed expression (no trailing `+`, etc.).
fn parse_exact_js_string_literal(expr: &str) -> Option<String> {
    let trimmed = trim_js_ws_and_comments(expr);
    let (value, end) = parse_js_string_literal(trimmed, 0)?;
    let trailing = trim_js_ws_and_comments(&trimmed[end..]);
    trailing.is_empty().then_some(value)
}

/// Parse a static JS string literal starting at `start`.
/// Rejects template literals containing `${` interpolation (returns `None`).
fn parse_js_string_literal(source: &str, start: usize) -> Option<(String, usize)> {
    let bytes = source.as_bytes();
    let quote = *bytes.get(start)?;
    if !matches!(quote, b'"' | b'\'' | b'`') {
        return None;
    }
    let mut out = String::new();
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            if i + 1 >= bytes.len() {
                return None;
            }
            let next = bytes[i + 1];
            match next {
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'\\' | b'"' | b'\'' | b'`' | b'/' => out.push(next as char),
                _ => {
                    // Reject complex escapes rather than guessing.
                    return None;
                }
            }
            i += 2;
            continue;
        }
        if quote == b'`' && b == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            // Dynamic template interpolation — fail open.
            return None;
        }
        if b == quote {
            return Some((out, i + 1));
        }
        if quote != b'`' && (b == b'\n' || b == b'\r') {
            return None;
        }
        let ch = source[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }
    None
}

fn skip_any_quoted(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn skip_line_comment(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    i
}

fn skip_block_comment(bytes: &[u8], mut i: usize) -> usize {
    i += 2;
    while i + 1 < bytes.len() {
        if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            return i + 2;
        }
        i += 1;
    }
    bytes.len()
}

fn skip_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i = skip_line_comment(bytes, i);
        } else if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i = skip_block_comment(bytes, i);
        } else {
            break;
        }
    }
    i
}

fn trim_js_ws_and_comments(s: &str) -> &str {
    let bytes = s.as_bytes();
    let start = skip_ws_and_comments(bytes, 0);
    let mut end = bytes.len();
    loop {
        while end > start && bytes[end - 1].is_ascii_whitespace() {
            end -= 1;
        }
        // Strip trailing block comment `/* ... */` if present.
        if end >= start + 4 && bytes[end - 2] == b'*' && bytes[end - 1] == b'/' {
            if let Some(open) = s[start..end - 2].rfind("/*") {
                end = start + open;
                continue;
            }
        }
        break;
    }
    &s[start..end]
}

fn prev_significant_byte(bytes: &[u8], idx: usize) -> Option<u8> {
    let mut i = idx;
    while i > 0 {
        i -= 1;
        if !bytes[i].is_ascii_whitespace() {
            return Some(bytes[i]);
        }
    }
    None
}

fn is_js_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_js_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expo_router_package_json_and_app_config_extraction() {
        let pkg = r#"{ "name": "@waylode/mobile", "main": "expo-router/entry" }"#;
        let anns = extract_framework_route_annotations("apps/mobile/package.json", pkg);
        assert_eq!(anns.len(), 2);
        let parsed: Vec<_> = anns
            .iter()
            .map(|a| parse_route_root_target(&a.target_symbol).expect("valid target"))
            .collect();
        assert_eq!(parsed[0].framework_id, "expo-router");
        assert_eq!(parsed[0].package_dir, "apps/mobile");
        assert_eq!(parsed[0].route_root, "app");
        assert!(!parsed[0].is_custom_root);
        assert_eq!(parsed[1].route_root, "src/app");
        assert!(anns[0].details.contains("apps/mobile/package.json"));
        assert!(anns[0].details.contains("Expo Router"));

        let app_config_ts = r#"
            export default function expoConfig() {
                return {
                    name: "Waylode",
                    plugins: [
                        "expo-router",
                        ["expo-updates", { username: "gitpulse" }],
                        ["./plugins/with-nse", { appGroup: "group.com.gitpulse.mobile" }],
                        dynamicPlugin,
                        `./plugins/${envName}`,
                        "./plugins/" + suffix,
                    ],
                };
            }
        "#;
        let cfg_anns =
            extract_framework_route_annotations("apps/mobile/app.config.ts", app_config_ts);
        assert_eq!(cfg_anns.len(), 2);
        assert!(cfg_anns[0].details.contains("apps/mobile/app.config.ts"));

        let plugin_specs =
            extract_framework_plugin_specs("apps/mobile/app.config.ts", app_config_ts);
        assert_eq!(plugin_specs, vec!["./plugins/with-nse".to_string()]);
    }

    #[test]
    fn expo_router_app_json_custom_root_and_relative_plugin() {
        let app_json = r#"{
            "expo": {
                "plugins": [
                    ["expo-router", { "root": "./src/screens" }],
                    "./plugins/custom-native",
                    ["../shared/plugins/analytics", {}]
                ]
            }
        }"#;
        let anns = extract_framework_route_annotations("apps/mobile/app.json", app_json);
        assert_eq!(anns.len(), 1);
        let parsed = parse_route_root_target(&anns[0].target_symbol).unwrap();
        assert_eq!(parsed.framework_id, "expo-router");
        assert_eq!(parsed.package_dir, "apps/mobile");
        assert_eq!(parsed.route_root, "src/screens");
        assert!(parsed.is_custom_root);

        let specs = extract_framework_plugin_specs("apps/mobile/app.json", app_json);
        assert_eq!(
            specs,
            vec![
                "../shared/plugins/analytics".to_string(),
                "./plugins/custom-native".to_string()
            ]
        );
    }

    #[test]
    fn nextjs_manifest_and_convention_matching() {
        let pkg = r#"{ "name": "web", "dependencies": { "next": "15.0.0" } }"#;
        let anns = extract_framework_route_annotations("apps/web/package.json", pkg);
        assert_eq!(anns.len(), 5);
        assert!(anns.iter().all(|a| {
            parse_route_root_target(&a.target_symbol)
                .is_some_and(|p| p.framework_id == "nextjs" && p.package_dir == "apps/web")
        }));

        let cfg_anns = extract_framework_route_annotations(
            "apps/web/next.config.mjs",
            "export default { reactStrictMode: true };",
        );
        assert_eq!(cfg_anns.len(), 5);

        // App Router special files match; colocated helpers do not.
        for valid in [
            "app/page.tsx",
            "app/layout.tsx",
            "app/api/users/route.ts",
            "app/dashboard/loading.tsx",
            "app/dashboard/error.tsx",
            "app/not-found.tsx",
            "app/template.tsx",
            "app/@modal/default.tsx",
            "app/middleware.ts",
        ] {
            assert!(
                matches_framework_route("app", RouteConvention::NextAppRouter, valid),
                "{valid} should match Next.js App Router"
            );
        }
        for invalid in [
            "app/dashboard/helper.ts",
            "app/components/Card.tsx",
            "app/page.d.ts",
            "src/app/page.tsx",
        ] {
            assert!(
                !matches_framework_route("app", RouteConvention::NextAppRouter, invalid),
                "{invalid} must not match Next.js App Router under app/"
            );
        }
        assert!(matches_framework_route(
            "",
            RouteConvention::NextMiddleware,
            "middleware.ts"
        ));
        assert!(matches_framework_route(
            "",
            RouteConvention::NextMiddleware,
            "src/middleware.js"
        ));
        assert!(!matches_framework_route(
            "",
            RouteConvention::NextMiddleware,
            "lib/middleware.ts"
        ));
    }

    #[test]
    fn sveltekit_manifest_and_convention_matching() {
        let pkg = r#"{ "name": "site", "devDependencies": { "@sveltejs/kit": "^2.0.0" } }"#;
        let anns = extract_framework_route_annotations("package.json", pkg);
        assert_eq!(anns.len(), 2);

        let cfg_anns =
            extract_framework_route_annotations("svelte.config.js", "export default {};");
        assert_eq!(cfg_anns.len(), 2);

        for valid in [
            "src/routes/+page.svelte",
            "src/routes/+page.ts",
            "src/routes/+page.server.ts",
            "src/routes/blog/[slug]/+layout.svelte",
            "src/routes/blog/[slug]/+layout.server.js",
            "src/routes/api/+server.ts",
            "src/routes/+error.svelte",
            "src/routes/admin/+page@root.svelte",
        ] {
            assert!(
                matches_framework_route("src/routes", RouteConvention::SvelteKitRoutes, valid),
                "{valid} should match SvelteKit routes"
            );
        }
        for invalid in [
            "src/routes/helper.ts",
            "src/routes/Card.svelte",
            "src/routes/page.ts",
            "src/routes/+utils.ts",
            "src/routes/+error.ts",
        ] {
            assert!(
                !matches_framework_route("src/routes", RouteConvention::SvelteKitRoutes, invalid),
                "{invalid} must not match SvelteKit routes"
            );
        }
        assert!(matches_framework_route(
            "src",
            RouteConvention::SvelteKitHooks,
            "src/hooks.server.ts"
        ));
        assert!(matches_framework_route(
            "src",
            RouteConvention::SvelteKitHooks,
            "src/hooks.client.js"
        ));
        assert!(!matches_framework_route(
            "src",
            RouteConvention::SvelteKitHooks,
            "src/hooks.ts"
        ));
    }

    #[test]
    fn nuxt_manifest_and_config_plugins_extraction() {
        let pkg = r#"{ "name": "nuxt-app", "dependencies": { "nuxt": "^3.15.0" } }"#;
        let anns = extract_framework_route_annotations("apps/nuxt/package.json", pkg);
        assert_eq!(anns.len(), 5);

        let nuxt_cfg = r#"
            export default defineNuxtConfig({
                modules: [
                    '@nuxtjs/tailwindcss',
                    './modules/analytics',
                    ['./modules/i18n', { locale: 'en' }],
                    dynamicMod(),
                ],
                plugins: [
                    './plugins/auth.client.ts',
                    { src: './plugins/telemetry.ts', mode: 'server' },
                    `./plugins/${env}`,
                ],
            });
        "#;
        let cfg_anns = extract_framework_route_annotations("apps/nuxt/nuxt.config.ts", nuxt_cfg);
        assert_eq!(cfg_anns.len(), 5);

        let specs = extract_framework_plugin_specs("apps/nuxt/nuxt.config.ts", nuxt_cfg);
        assert_eq!(
            specs,
            vec![
                "./modules/analytics".to_string(),
                "./modules/i18n".to_string(),
                "./plugins/auth.client.ts".to_string(),
                "./plugins/telemetry.ts".to_string(),
            ]
        );
    }

    #[test]
    fn non_framework_manifest_emits_nothing() {
        let pkg = r#"{ "name": "plain-pkg", "dependencies": { "lodash": "^4.17.21" } }"#;
        assert!(extract_framework_route_annotations("packages/plain/package.json", pkg).is_empty());
        assert!(extract_framework_plugin_specs("packages/plain/package.json", pkg).is_empty());
    }
}
