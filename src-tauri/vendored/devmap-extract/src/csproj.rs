//! C# `.csproj` project manifest discovery and strict XML parsing.
//!
//! Parses MSBuild SDK-style `.csproj` files for:
//! - `<Project Sdk="...">`
//! - `<ImplicitUsings>enable|true|disable|false</ImplicitUsings>`
//! - `<Using Include="..." Alias="..." Static="true|false" />`
//! - `<Using Remove="..." />`
//!
//! Fails closed by recording explicit `unmodelled_diagnostics` on:
//! - Malformed XML (unbalanced tags, unclosed quotes/comments, non-`<Project>` root, empty file)
//! - Dynamic MSBuild `<Choose>` elements
//! - MSBuild `<Import Project="..." />` (including `Directory.Build.props`)
//! - Conditional `<Using Condition="...">`, `<ImplicitUsings Condition="...">`, or
//!   `<ItemGroup Condition="...">` / `<PropertyGroup Condition="...">` containing
//!   `<Using>` or `<ImplicitUsings>`.

use serde::{Deserialize, Serialize};

use crate::model::{
    CSharpUsingFact, CSharpUsingKind, Extraction, TextRange, MAX_CSHARP_USINGS_PER_FILE,
};

/// Whether `file_name` is a C# project file (`*.csproj`, ASCII case-insensitive).
pub fn is_csproj_name(file_name: &str) -> bool {
    // Compared as bytes: a name ending in multi-byte UTF-8 (`a\u{202e}b`,
    // `本`) must answer `false`, not panic slicing inside a character.
    let name = file_name.as_bytes();
    name.len() > ".csproj".len()
        && name[name.len() - ".csproj".len()..].eq_ignore_ascii_case(b".csproj")
}

/// One parsed `.csproj` project manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CSharpProjectManifest {
    /// Repo-relative directory containing the `.csproj` file (`""` at repo root).
    pub dir: String,
    /// Repo-relative path to the `.csproj` file (e.g. `"Api/Api.csproj"`).
    pub path: String,
    /// `<Using Include="..." Alias="..." Static="..." />` items declared in the project.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub usings: Vec<CSharpUsingFact>,
    /// `<Using Remove="..." />` namespaces/types removed from implicit usings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_usings: Vec<String>,
    /// True when `<ImplicitUsings>enable</ImplicitUsings>` (or `true`) is active.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub implicit_usings: bool,
    /// `<Project Sdk="...">` attribute value, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdk: Option<String>,
    /// Explicit fail-closed diagnostics for malformed XML or dynamic MSBuild
    /// constructs (`<Choose>`, `<Import>`, conditional `<Using>` / `<ImplicitUsings>`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmodelled_diagnostics: Vec<String>,
}

/// Standard .NET 6+ implicit global usings for `Microsoft.NET.Sdk`.
pub const NET_SDK_IMPLICIT_USINGS: &[&str] = &[
    "System",
    "System.Collections.Generic",
    "System.IO",
    "System.Linq",
    "System.Net.Http",
    "System.Threading",
    "System.Threading.Tasks",
];

/// Additional implicit global usings for `Microsoft.NET.Sdk.Web`.
pub const NET_WEB_SDK_EXTRA_USINGS: &[&str] = &[
    "System.Net.Http.Json",
    "Microsoft.AspNetCore.Builder",
    "Microsoft.AspNetCore.Hosting",
    "Microsoft.AspNetCore.Http",
    "Microsoft.AspNetCore.Routing",
    "Microsoft.Extensions.Configuration",
    "Microsoft.Extensions.DependencyInjection",
    "Microsoft.Extensions.Hosting",
    "Microsoft.Extensions.Logging",
];

/// Additional implicit global usings for `Microsoft.NET.Sdk.Worker`.
pub const NET_WORKER_SDK_EXTRA_USINGS: &[&str] = &[
    "Microsoft.Extensions.Configuration",
    "Microsoft.Extensions.DependencyInjection",
    "Microsoft.Extensions.Hosting",
    "Microsoft.Extensions.Logging",
];

/// Return the implicit global using namespaces implied by `<ImplicitUsings>enable</ImplicitUsings>`
/// for the given `<Project Sdk="...">` attribute.
pub fn implicit_usings_for_sdk(sdk: Option<&str>) -> Vec<&'static str> {
    let mut out = NET_SDK_IMPLICIT_USINGS.to_vec();
    if let Some(sdk) = sdk {
        let primary = sdk.split('/').next().unwrap_or(sdk).trim();
        if primary.eq_ignore_ascii_case("Microsoft.NET.Sdk.Web") {
            out.extend_from_slice(NET_WEB_SDK_EXTRA_USINGS);
        } else if primary.eq_ignore_ascii_case("Microsoft.NET.Sdk.Worker") {
            out.extend_from_slice(NET_WORKER_SDK_EXTRA_USINGS);
        }
    }
    out
}

/// Nearest enclosing `.csproj` root directory for a repo-relative C# file path.
///
/// Expects `projects` in any order and picks the deepest `project.dir` that
/// encloses `file_path` (with `""` enclosing every path as a repo-root fallback).
pub fn nearest_csharp_project_dir<'a>(
    file_path: &str,
    projects: &'a [CSharpProjectManifest],
) -> Option<&'a str> {
    let mut best: Option<(usize, &'a str)> = None;
    for proj in projects {
        let matches = proj.dir.is_empty()
            || file_path == proj.dir
            || file_path
                .strip_prefix(proj.dir.as_str())
                .is_some_and(|rest| rest.starts_with('/'));
        if !matches {
            continue;
        }
        let depth = if proj.dir.is_empty() {
            0
        } else {
            proj.dir.split('/').count()
        };
        let better = match best {
            None => true,
            Some((best_depth, best_dir)) => {
                depth > best_depth || (depth == best_depth && proj.dir.len() > best_dir.len())
            }
        };
        if better {
            best = Some((depth, proj.dir.as_str()));
        }
    }
    best.map(|(_, dir)| dir)
}

/// Associate each C# [`Extraction`] with its nearest enclosing `.csproj` root
/// directory, or `None` (default bucket `""`) when no `.csproj` encloses it.
pub fn associate_csharp_projects(
    extractions: &mut [Extraction],
    projects: &[CSharpProjectManifest],
) {
    for ext in extractions.iter_mut() {
        if ext.language != "csharp" {
            continue;
        }
        ext.csharp_project_root =
            nearest_csharp_project_dir(&ext.file_path, projects).map(str::to_string);
    }
}

/// Normalize a C# namespace/type target (strip whitespace, leading `global::`,
/// generic args, and `::` -> `.`). Pure Rust so `--no-default-features` builds.
fn normalize_target(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    let mut angle_depth: usize = 0;
    for ch in raw.chars() {
        match ch {
            '<' => angle_depth += 1,
            '>' => angle_depth = angle_depth.saturating_sub(1),
            c if angle_depth == 0 && !c.is_whitespace() => cleaned.push(c),
            _ => {}
        }
    }
    cleaned
        .strip_prefix("global::")
        .unwrap_or(&cleaned)
        .replace("::", ".")
        .trim_matches('.')
        .to_string()
}

fn unescape_xml(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    raw.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

/// Parse a `.csproj` XML document at repo-relative `rel_path`.
///
/// Always returns a [`CSharpProjectManifest`]; malformed XML or dynamic MSBuild
/// constructs populate `unmodelled_diagnostics` so the resolver fails closed
/// for this project instead of guessing.
pub fn parse_csproj(rel_path: &str, source: &str) -> CSharpProjectManifest {
    let dir = rel_path
        .rsplit_once('/')
        .map(|(d, _)| d.to_string())
        .unwrap_or_default();
    let mut manifest = CSharpProjectManifest {
        dir,
        path: rel_path.to_string(),
        ..Default::default()
    };

    let text = source.strip_prefix('\u{feff}').unwrap_or(source);
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    // Stack of open elements: (tag_name, has_condition_attr).
    let mut stack: Vec<(String, bool)> = Vec::new();
    let mut saw_root = false;
    let mut root_closed = false;
    let mut current_text = String::new();

    let push_diag = |diags: &mut Vec<String>, msg: String| {
        if !diags.contains(&msg) {
            diags.push(msg);
        }
    };

    while i < len {
        if bytes[i] != b'<' {
            let start = i;
            while i < len && bytes[i] != b'<' {
                i += 1;
            }
            let chunk = &text[start..i];
            if !stack.is_empty() {
                current_text.push_str(chunk);
            } else if !chunk.trim().is_empty() {
                push_diag(
                    &mut manifest.unmodelled_diagnostics,
                    format!("malformed .csproj XML in `{rel_path}`: unexpected text outside root"),
                );
                return manifest;
            }
            continue;
        }

        // XML comment: <!-- ... -->
        if text[i..].starts_with("<!--") {
            let Some(end_rel) = text[i + 4..].find("-->") else {
                push_diag(
                    &mut manifest.unmodelled_diagnostics,
                    format!("malformed .csproj XML in `{rel_path}`: unclosed comment"),
                );
                return manifest;
            };
            i = i + 4 + end_rel + 3;
            continue;
        }

        // Processing instruction: <? ... ?>
        if text[i..].starts_with("<?") {
            let Some(end_rel) = text[i + 2..].find("?>") else {
                push_diag(
                    &mut manifest.unmodelled_diagnostics,
                    format!(
                        "malformed .csproj XML in `{rel_path}`: unclosed processing instruction"
                    ),
                );
                return manifest;
            };
            i = i + 2 + end_rel + 2;
            continue;
        }

        // CDATA section: <![CDATA[ ... ]]>
        if text[i..].starts_with("<![CDATA[") {
            let Some(end_rel) = text[i + 9..].find("]]>") else {
                push_diag(
                    &mut manifest.unmodelled_diagnostics,
                    format!("malformed .csproj XML in `{rel_path}`: unclosed CDATA"),
                );
                return manifest;
            };
            if !stack.is_empty() {
                current_text.push_str(&text[i + 9..i + 9 + end_rel]);
            }
            i = i + 9 + end_rel + 3;
            continue;
        }

        // Closing tag: </Name>
        if text[i..].starts_with("</") {
            i += 2;
            let name_start = i;
            while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                i += 1;
            }
            let close_name = &text[name_start..i];
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= len || bytes[i] != b'>' || close_name.is_empty() {
                push_diag(
                    &mut manifest.unmodelled_diagnostics,
                    format!("malformed .csproj XML in `{rel_path}`: invalid closing tag"),
                );
                return manifest;
            }
            i += 1;

            let Some((open_name, open_cond)) = stack.pop() else {
                push_diag(
                    &mut manifest.unmodelled_diagnostics,
                    format!(
                        "malformed .csproj XML in `{rel_path}`: unexpected closing tag `</{close_name}>`"
                    ),
                );
                return manifest;
            };
            if open_name != close_name {
                push_diag(
                    &mut manifest.unmodelled_diagnostics,
                    format!(
                        "malformed .csproj XML in `{rel_path}`: mismatched closing tag `</{close_name}>` for `<{open_name}>`"
                    ),
                );
                return manifest;
            }

            if open_name.eq_ignore_ascii_case("ImplicitUsings") {
                let any_ancestor_cond = open_cond || stack.iter().any(|(_, c)| *c);
                if any_ancestor_cond {
                    push_diag(
                        &mut manifest.unmodelled_diagnostics,
                        format!(
                            "csproj `{rel_path}` has conditional `<ImplicitUsings>`; project usings unmodelled"
                        ),
                    );
                } else {
                    let val = unescape_xml(current_text.trim());
                    if val.eq_ignore_ascii_case("enable") || val.eq_ignore_ascii_case("true") {
                        manifest.implicit_usings = true;
                    } else if val.eq_ignore_ascii_case("disable")
                        || val.eq_ignore_ascii_case("false")
                    {
                        manifest.implicit_usings = false;
                    }
                }
            }
            current_text.clear();

            if stack.is_empty() {
                root_closed = true;
            }
            continue;
        }

        // Opening or self-closing tag: <Name attr="val" ... [/]>
        if root_closed {
            push_diag(
                &mut manifest.unmodelled_diagnostics,
                format!("malformed .csproj XML in `{rel_path}`: multiple root elements"),
            );
            return manifest;
        }
        i += 1; // skip '<'
        let name_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/' {
            i += 1;
        }
        let tag_name = &text[name_start..i];
        if tag_name.is_empty()
            || !tag_name
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        {
            push_diag(
                &mut manifest.unmodelled_diagnostics,
                format!("malformed .csproj XML in `{rel_path}`: invalid tag name"),
            );
            return manifest;
        }

        let mut attrs: Vec<(String, String)> = Vec::new();
        let mut self_closing = false;
        loop {
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= len {
                push_diag(
                    &mut manifest.unmodelled_diagnostics,
                    format!("malformed .csproj XML in `{rel_path}`: unclosed tag `<{tag_name}>`"),
                );
                return manifest;
            }
            if bytes[i] == b'>' {
                i += 1;
                break;
            }
            if text[i..].starts_with("/>") {
                self_closing = true;
                i += 2;
                break;
            }
            // Attribute name
            let attr_start = i;
            while i < len
                && !bytes[i].is_ascii_whitespace()
                && bytes[i] != b'='
                && bytes[i] != b'>'
                && bytes[i] != b'/'
            {
                i += 1;
            }
            let attr_name = &text[attr_start..i];
            if attr_name.is_empty() {
                push_diag(
                    &mut manifest.unmodelled_diagnostics,
                    format!("malformed .csproj XML in `{rel_path}`: invalid attribute in `<{tag_name}>`"),
                );
                return manifest;
            }
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= len || bytes[i] != b'=' {
                push_diag(
                    &mut manifest.unmodelled_diagnostics,
                    format!("malformed .csproj XML in `{rel_path}`: missing `=` for attribute `{attr_name}`"),
                );
                return manifest;
            }
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= len || (bytes[i] != b'"' && bytes[i] != b'\'') {
                push_diag(
                    &mut manifest.unmodelled_diagnostics,
                    format!(
                        "malformed .csproj XML in `{rel_path}`: unquoted attribute `{attr_name}`"
                    ),
                );
                return manifest;
            }
            let quote = bytes[i];
            i += 1;
            let val_start = i;
            while i < len && bytes[i] != quote {
                i += 1;
            }
            if i >= len {
                push_diag(
                    &mut manifest.unmodelled_diagnostics,
                    format!(
                        "malformed .csproj XML in `{rel_path}`: unclosed attribute `{attr_name}`"
                    ),
                );
                return manifest;
            }
            let attr_val = unescape_xml(&text[val_start..i]);
            i += 1; // closing quote
            attrs.push((attr_name.to_string(), attr_val));
        }

        let attr_get = |name: &str| -> Option<&str> {
            attrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        };

        let has_condition = attr_get("Condition").is_some_and(|c| !c.trim().is_empty());

        if !saw_root {
            saw_root = true;
            if !tag_name.eq_ignore_ascii_case("Project") {
                push_diag(
                    &mut manifest.unmodelled_diagnostics,
                    format!(
                        "malformed .csproj XML in `{rel_path}`: expected `<Project>` root, found `<{tag_name}>`"
                    ),
                );
                return manifest;
            }
            if let Some(sdk) = attr_get("Sdk").map(str::trim).filter(|s| !s.is_empty()) {
                manifest.sdk = Some(sdk.to_string());
            }
        } else if tag_name.eq_ignore_ascii_case("Choose") {
            push_diag(
                &mut manifest.unmodelled_diagnostics,
                format!(
                    "csproj `{rel_path}` contains dynamic MSBuild `<Choose>` element; project usings unmodelled"
                ),
            );
        } else if tag_name.eq_ignore_ascii_case("Import") {
            let proj = attr_get("Project").unwrap_or("<unknown>");
            push_diag(
                &mut manifest.unmodelled_diagnostics,
                format!(
                    "csproj `{rel_path}` contains MSBuild `<Import Project=\"{proj}\">`; project usings unmodelled"
                ),
            );
        } else if tag_name.eq_ignore_ascii_case("Using") {
            let any_cond = has_condition || stack.iter().any(|(_, c)| *c);
            if any_cond {
                push_diag(
                    &mut manifest.unmodelled_diagnostics,
                    format!(
                        "csproj `{rel_path}` has conditional `<Using>` directive; project usings unmodelled"
                    ),
                );
            } else {
                if let Some(remove) = attr_get("Remove") {
                    for part in remove.split(';') {
                        let norm = normalize_target(part);
                        if !norm.is_empty() && !manifest.removed_usings.contains(&norm) {
                            manifest.removed_usings.push(norm);
                        }
                    }
                }
                if let Some(include) = attr_get("Include") {
                    let alias = attr_get("Alias")
                        .map(|a| a.trim().to_string())
                        .filter(|a| !a.is_empty());
                    let is_static =
                        attr_get("Static").is_some_and(|s| s.trim().eq_ignore_ascii_case("true"));
                    for part in include.split(';') {
                        let target = normalize_target(part);
                        if target.is_empty() {
                            continue;
                        }
                        if manifest.usings.len() >= MAX_CSHARP_USINGS_PER_FILE {
                            push_diag(
                                &mut manifest.unmodelled_diagnostics,
                                format!(
                                    "csproj `{rel_path}` exceeded `<Using>` cap ({MAX_CSHARP_USINGS_PER_FILE})"
                                ),
                            );
                            break;
                        }
                        let kind = if alias.is_some() {
                            CSharpUsingKind::Alias
                        } else if is_static {
                            CSharpUsingKind::Static
                        } else {
                            CSharpUsingKind::Namespace
                        };
                        manifest.usings.push(CSharpUsingFact {
                            kind,
                            scope_span: TextRange {
                                start_byte: 0,
                                end_byte: 0,
                            },
                            target,
                            alias: alias.clone(),
                            is_global: true,
                        });
                    }
                }
            }
        }

        current_text.clear();
        if !self_closing {
            stack.push((tag_name.to_string(), has_condition));
        } else if stack.is_empty() {
            root_closed = true;
        }
    }

    if !saw_root {
        push_diag(
            &mut manifest.unmodelled_diagnostics,
            format!("malformed .csproj XML in `{rel_path}`: empty document"),
        );
    } else if !stack.is_empty() {
        let unclosed = stack.last().map(|(n, _)| n.as_str()).unwrap_or("");
        push_diag(
            &mut manifest.unmodelled_diagnostics,
            format!("malformed .csproj XML in `{rel_path}`: unclosed tag `<{unclosed}>`"),
        );
    }

    manifest.usings.sort();
    manifest.usings.dedup();
    manifest.removed_usings.sort();
    manifest.removed_usings.dedup();
    manifest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sdk_using_items_and_implicit_usings() {
        let xml = r#"<Project Sdk="Microsoft.NET.Sdk.Web">
  <PropertyGroup>
    <TargetFramework>net8.0</TargetFramework>
    <ImplicitUsings>enable</ImplicitUsings>
  </PropertyGroup>
  <ItemGroup>
    <Using Include="Api.Models" />
    <Using Include="Api.Helpers.MathUtil" Static="true" />
    <Using Include="Api.Services.OrderService" Alias="Orders" />
    <Using Remove="System.Net.Http" />
  </ItemGroup>
</Project>"#;
        let parsed = parse_csproj("Api/Api.csproj", xml);
        assert_eq!(parsed.dir, "Api");
        assert_eq!(parsed.path, "Api/Api.csproj");
        assert_eq!(parsed.sdk.as_deref(), Some("Microsoft.NET.Sdk.Web"));
        assert!(parsed.implicit_usings);
        assert!(parsed.unmodelled_diagnostics.is_empty());
        assert_eq!(parsed.removed_usings, vec!["System.Net.Http".to_string()]);
        assert_eq!(parsed.usings.len(), 3);
        assert!(parsed
            .usings
            .iter()
            .any(|u| u.kind == CSharpUsingKind::Namespace
                && u.target == "Api.Models"
                && u.is_global));
        assert!(parsed
            .usings
            .iter()
            .any(|u| u.kind == CSharpUsingKind::Static
                && u.target == "Api.Helpers.MathUtil"
                && u.is_global));
        assert!(parsed
            .usings
            .iter()
            .any(|u| u.kind == CSharpUsingKind::Alias
                && u.target == "Api.Services.OrderService"
                && u.alias.as_deref() == Some("Orders")
                && u.is_global));
    }

    #[test]
    fn fails_closed_on_malformed_xml_choose_and_imports() {
        let malformed = parse_csproj("Bad/Bad.csproj", "<Project><ItemGroup></Project>");
        assert!(
            malformed
                .unmodelled_diagnostics
                .iter()
                .any(|d| d.contains("malformed")),
            "expected malformed XML diagnostic, got: {:?}",
            malformed.unmodelled_diagnostics
        );

        let with_choose = parse_csproj(
            "Dyn/Dyn.csproj",
            "<Project Sdk=\"Microsoft.NET.Sdk\"><Choose><When Condition=\"true\"><ItemGroup><Using Include=\"Foo\" /></ItemGroup></When></Choose></Project>",
        );
        assert!(
            with_choose
                .unmodelled_diagnostics
                .iter()
                .any(|d| d.contains("<Choose>")),
            "expected <Choose> diagnostic, got: {:?}",
            with_choose.unmodelled_diagnostics
        );

        let with_import = parse_csproj(
            "Imp/Imp.csproj",
            "<Project Sdk=\"Microsoft.NET.Sdk\"><Import Project=\"../Directory.Build.props\" /></Project>",
        );
        assert!(
            with_import
                .unmodelled_diagnostics
                .iter()
                .any(|d| d.contains("Directory.Build.props")),
            "expected Directory.Build.props diagnostic, got: {:?}",
            with_import.unmodelled_diagnostics
        );
    }

    #[test]
    fn nearest_project_picks_deepest_enclosing_root() {
        let projects = vec![
            CSharpProjectManifest {
                dir: "".to_string(),
                path: "Root.csproj".to_string(),
                ..Default::default()
            },
            CSharpProjectManifest {
                dir: "src/Api".to_string(),
                path: "src/Api/Api.csproj".to_string(),
                ..Default::default()
            },
            CSharpProjectManifest {
                dir: "src/ApiTests".to_string(),
                path: "src/ApiTests/ApiTests.csproj".to_string(),
                ..Default::default()
            },
        ];
        assert_eq!(
            nearest_csharp_project_dir("src/Api/Controllers/Order.cs", &projects),
            Some("src/Api")
        );
        assert_eq!(
            nearest_csharp_project_dir("src/ApiTests/OrderTests.cs", &projects),
            Some("src/ApiTests")
        );
        assert_eq!(
            nearest_csharp_project_dir("Other/Program.cs", &projects),
            Some("")
        );
    }
}
