//! Strict allowlist sanitizer for generated Mermaid SVG markup.
//!
//! Modeled on `sanitize_mathml`: every element tag and attribute is verified
//! against a static allowlist of inert geometry and text primitives. Any
//! active element (`<script>`, `<foreignObject>`, `<use>`, `<image>`, `<a>`,
//! `<style>`, `<animate>`, …), event handler (`on*`), active URL scheme
//! (`javascript:`, `vbscript:`, `data:`), or external reference (`url(`,
//! `href`, `xlink:href`, `src`) causes sanitization to reject the SVG (`None`)
//! so the caller falls back to the preserved source block.

/// Static SVG geometry and text elements permitted in rendered diagrams.
const SVG_ELEMENTS: &[&str] = &[
    "svg", "g", "rect", "circle", "ellipse", "line", "polyline", "polygon", "path", "text",
    "tspan", "title", "desc",
];

/// Inert SVG attributes permitted on allowlisted elements.
///
/// `style`, `href`, `xlink:href`, `src`, and `on*` are deliberately excluded.
const SVG_ATTRIBUTES: &[&str] = &[
    "xmlns",
    "viewbox",
    "width",
    "height",
    "role",
    "aria-label",
    "class",
    "x",
    "y",
    "x1",
    "y1",
    "x2",
    "y2",
    "cx",
    "cy",
    "r",
    "rx",
    "ry",
    "d",
    "points",
    "fill",
    "fill-opacity",
    "stroke",
    "stroke-width",
    "stroke-dasharray",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-opacity",
    "opacity",
    "font-family",
    "font-size",
    "font-weight",
    "font-style",
    "text-anchor",
    "dominant-baseline",
    "dx",
    "dy",
    "transform",
];

/// Validates `markup` against the static SVG allowlist and returns a clean
/// string, or `None` if any disallowed element, attribute, or value appears.
pub fn sanitize_svg(markup: &str, max_bytes: usize) -> Option<String> {
    if markup.is_empty() || markup.len() > max_bytes {
        return None;
    }
    let trimmed = markup.trim();
    if !trimmed.starts_with("<svg") || !trimmed.ends_with("</svg>") {
        return None;
    }

    let bytes = trimmed.as_bytes();
    let mut out = String::with_capacity(trimmed.len() + 32);
    let mut stack: Vec<&str> = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'<' => {
                // Reject XML comments, CDATA, processing instructions, DOCTYPE.
                if matches!(bytes.get(i + 1), Some(b'!' | b'?')) {
                    return None;
                }
                let closing = bytes.get(i + 1) == Some(&b'/');
                let name_start = i + 1 + usize::from(closing);
                let mut j = name_start;
                while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
                    j += 1;
                }
                let name = &trimmed[name_start..j];
                if name.is_empty() || !SVG_ELEMENTS.contains(&name) {
                    return None;
                }
                let end = i + trimmed[i..].find('>')?;
                let inner = &trimmed[j..end];
                // Disallow nested `<` inside a tag.
                if inner.contains('<') {
                    return None;
                }
                let self_closing = !closing && inner.trim_end().ends_with('/');
                let attrs = if self_closing {
                    inner.trim_end().trim_end_matches('/').trim()
                } else {
                    inner.trim()
                };

                if closing {
                    if !attrs.is_empty() {
                        return None;
                    }
                    let expected = stack.pop()?;
                    if expected != name {
                        return None;
                    }
                } else {
                    if !svg_attributes_are_safe(name, attrs) {
                        return None;
                    }
                    if !self_closing {
                        stack.push(name);
                    }
                }

                out.push_str(&trimmed[i..=end]);
                if out.len() > max_bytes {
                    return None;
                }
                i = end + 1;
            }
            b'>' => {
                out.push_str("&gt;");
                i += 1;
            }
            b'&' => {
                let entity = trimmed[i + 1..].find(';').filter(|&n| {
                    n > 0
                        && n <= 10
                        && trimmed[i + 1..i + 1 + n]
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'#')
                });
                match entity {
                    Some(_) => out.push('&'),
                    None => out.push_str("&amp;"),
                }
                i += 1;
            }
            _ => {
                let next = trimmed[i..]
                    .find(['<', '>', '&'])
                    .map_or(trimmed.len(), |n| i + n);
                out.push_str(&trimmed[i..next]);
                if out.len() > max_bytes {
                    return None;
                }
                i = next;
            }
        }
    }

    if !stack.is_empty() {
        return None;
    }
    Some(out)
}

fn svg_attributes_are_safe(element: &str, attributes: &str) -> bool {
    let mut rest = attributes;
    while !rest.is_empty() {
        let Some(eq) = rest.find('=') else {
            return false;
        };
        let raw_name = rest[..eq].trim();
        let name = raw_name.to_ascii_lowercase();
        if name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || name.starts_with("on")
            || !SVG_ATTRIBUTES.contains(&name.as_str())
        {
            return false;
        }
        let after = rest[eq + 1..].trim_start();
        let Some(value_and_rest) = after.strip_prefix('"') else {
            return false;
        };
        let Some(close) = value_and_rest.find('"') else {
            return false;
        };
        let value = &value_and_rest[..close];

        if name == "xmlns" {
            if element != "svg" || value != "http://www.w3.org/2000/svg" {
                return false;
            }
        } else if !svg_attr_value_is_safe(value) {
            return false;
        }

        rest = value_and_rest[close + 1..].trim_start();
    }
    true
}

fn svg_attr_value_is_safe(value: &str) -> bool {
    if value.contains(['<', '>', '\\', '@', '`']) {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    !(lower.contains("javascript:")
        || lower.contains("vbscript:")
        || lower.contains("data:")
        || lower.contains("http:")
        || lower.contains("https:")
        || lower.contains("file:")
        || lower.contains("url(")
        || lower.contains("expression("))
}

#[cfg(test)]
mod tests {
    use super::sanitize_svg;

    const LIMIT: usize = 64 * 1024;

    #[test]
    fn allows_clean_static_svg() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" role="img" aria-label="Flow" viewBox="0 0 200 100" class="mermaid-svg"><rect x="10" y="10" width="80" height="40" rx="6" class="md-node" /><text x="50" y="34" text-anchor="middle" class="md-label">A &amp; B</text></svg>"#;
        assert_eq!(sanitize_svg(svg, LIMIT).as_deref(), Some(svg));
    }

    #[test]
    fn rejects_script_foreign_object_and_active_elements() {
        let payloads = [
            r#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg"><foreignObject width="100" height="100"><body xmlns="http://www.w3.org/1999/xhtml"><img src="x" onerror="alert(1)"/></body></foreignObject></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg"><a href="javascript:alert(1)"><text x="0" y="10">x</text></a></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg"><use href="https://evil.example/x.svg#a"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg"><image href="https://evil.example/a.png"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg"><style>@import url(https://evil.example/a.css);</style></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg"><animate attributeName="href" to="javascript:alert(1)"/></svg>"#,
        ];
        for payload in payloads {
            assert_eq!(sanitize_svg(payload, LIMIT), None, "must reject: {payload}");
        }
    }

    #[test]
    fn rejects_event_handlers_and_urls_in_attributes() {
        let payloads = [
            r#"<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)"></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg"><rect onclick="alert(1)" x="0" y="0" width="10" height="10"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg"><rect fill="url(https://evil.example/x)" x="0" y="0" width="10" height="10"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg"><rect style="background:url(x)" x="0" y="0" width="10" height="10"/></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg"><text x="0" y="10" aria-label="javascript:alert(1)">ok</text></svg>"#,
            r#"<svg xmlns="http://evil.example/svg"></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg"><!-- comment --></svg>"#,
        ];
        for payload in payloads {
            assert_eq!(sanitize_svg(payload, LIMIT), None, "must reject: {payload}");
        }
    }

    #[test]
    fn rejects_unbalanced_tags_and_oversized_output() {
        assert_eq!(
            sanitize_svg(
                r#"<svg xmlns="http://www.w3.org/2000/svg"><g></svg>"#,
                LIMIT
            ),
            None
        );
        let small = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect x="0" y="0" width="1" height="1"/></svg>"#;
        assert_eq!(sanitize_svg(small, 20), None);
    }
}
