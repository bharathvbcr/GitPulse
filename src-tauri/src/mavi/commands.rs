//! Unified command and skill registry for Mavi.
//!
//! Aggregates four sources into one typed list served by `cmd_mavi_list_commands`:
//! 1. Bundled Waylode skills embedded in `workbench::agy_plugin`.
//! 2. Local or remote `.claude/commands/**/*.md` and `.claude/skills/*/SKILL.md`
//!    files (bounded in file count, byte size, and symlink confinement).
//! 3. Live `system/init` `slash_commands`, `skills`, and `agents` arrays.
//! 4. Built-in native agent commands (`/compact`) and Mavi UI actions/prompts.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::ssh;

/// Maximum bytes read from a single markdown command or skill file (32 KiB).
pub(crate) const MAX_MARKDOWN_BYTES: usize = 32 * 1024;

/// Maximum `.claude/commands` markdown files scanned per workspace.
pub(crate) const MAX_COMMAND_FILES: usize = 64;

/// Maximum `.claude/skills/*/SKILL.md` directories scanned per workspace.
pub(crate) const MAX_SKILL_DIRS: usize = 64;

/// Maximum directory nesting depth under `.claude/commands`.
const MAX_COMMAND_DEPTH: usize = 2;

/// Maximum total bytes accepted from a remote SSH command-discovery script.
const MAX_REMOTE_COMMANDS_BYTES: usize = 512 * 1024;

/// Timeout for remote SSH `.claude/` discovery.
const REMOTE_COMMANDS_DEADLINE: Duration = Duration::from_secs(10);

/// Sentinel delimiting records returned by [`remote_list_commands_script`].
const REMOTE_RECORD_MARK: &str = "MAVI_CMD_REC";

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ListCommandsRequest {
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub dir: Option<String>,
    #[serde(default)]
    pub live_slash_commands: Vec<String>,
    #[serde(default)]
    pub live_skills: Vec<String>,
    #[serde(default)]
    pub live_agents: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviCommandEntry {
    pub id: String,
    pub command: String,
    pub label: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
    /// Filter tab category: `"agent"`, `"skills"`, or `"mavi"`.
    pub category: String,
    /// Origin badge: `"Waylode"`, `"Workspace"`, `"Session"`, `"Agent"`, or `"Mavi"`.
    pub source: String,
    /// Execution behavior: `"action"`, `"prompt"`, or `"native"`.
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub insert_text: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub requires_thread: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub requires_working: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub requires_start_page: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Frontmatter {
    pub name: Option<String>,
    pub description: Option<String>,
    pub argument_hint: Option<String>,
}

fn cap_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        let inner = &s[1..s.len() - 1];
        if s.starts_with('"') {
            return inner
                .replace(r#"\""#, "\"")
                .replace(r#"\\"#, "\\")
                .replace(r#"\n"#, " ");
        }
        return inner.replace("''", "'");
    }
    s.to_owned()
}

/// Parses bounded YAML frontmatter (`name`, `description`, `argument-hint`) from
/// a markdown document. Enforces [`MAX_MARKDOWN_BYTES`] so oversized content is
/// never processed unboundedly.
pub(crate) fn parse_frontmatter(raw: &str) -> Frontmatter {
    let capped = if raw.len() <= MAX_MARKDOWN_BYTES {
        raw
    } else {
        let mut end = MAX_MARKDOWN_BYTES;
        while !raw.is_char_boundary(end) {
            end -= 1;
        }
        &raw[..end]
    };
    let text = capped.strip_prefix('\u{feff}').unwrap_or(capped);
    let mut lines = text.lines();
    let Some(first) = lines.next() else {
        return Frontmatter::default();
    };
    if first.trim() != "---" {
        let fallback_desc = first_body_paragraph(text);
        return Frontmatter {
            description: fallback_desc.map(|d| cap_chars(&d, 280)),
            ..Frontmatter::default()
        };
    }

    let mut fm_lines: Vec<&str> = Vec::new();
    let mut closed = false;
    let mut body_lines: Vec<&str> = Vec::new();
    for line in lines {
        if !closed {
            let trimmed = line.trim();
            if trimmed == "---" || trimmed == "..." {
                closed = true;
            } else {
                fm_lines.push(line);
            }
        } else {
            body_lines.push(line);
        }
    }

    let mut out = Frontmatter::default();
    if closed {
        let mut idx = 0;
        while idx < fm_lines.len() {
            let line = fm_lines[idx];
            idx += 1;
            // Top-level keys only (no leading indentation).
            if line.starts_with(' ') || line.starts_with('\t') {
                continue;
            }
            let Some((key_raw, val_raw)) = line.split_once(':') else {
                continue;
            };
            let key = key_raw.trim();
            if !matches!(key, "name" | "description" | "argument-hint") {
                continue;
            }
            let val_trimmed = val_raw.trim();
            let value = if matches!(val_trimmed, "|" | "|-" | ">" | ">-") {
                let mut block = Vec::new();
                while idx < fm_lines.len() {
                    let next = fm_lines[idx];
                    if next.starts_with(' ') || next.starts_with('\t') {
                        block.push(next.trim());
                        idx += 1;
                    } else if next.trim().is_empty() {
                        idx += 1;
                    } else {
                        break;
                    }
                }
                block.join(" ")
            } else {
                unquote_yaml_scalar(val_trimmed)
            };
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            match key {
                "name" => out.name = Some(cap_chars(value, 128)),
                "description" => out.description = Some(cap_chars(value, 280)),
                "argument-hint" => out.argument_hint = Some(cap_chars(value, 160)),
                _ => {}
            }
        }
    }

    if out.description.is_none() {
        let body = body_lines.join("\n");
        if let Some(desc) = first_body_paragraph(&body) {
            out.description = Some(cap_chars(&desc, 280));
        }
    }
    out
}

fn first_body_paragraph(body: &str) -> Option<String> {
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("```") {
            continue;
        }
        return Some(trimmed.to_owned());
    }
    None
}

/// Checks that `path` is not a symlink and resolves strictly inside `canon_root`.
fn is_confined_non_symlink(canon_root: &Path, path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return false;
    }
    let Ok(canon) = fs::canonicalize(path) else {
        return false;
    };
    canon.starts_with(canon_root)
}

/// Reads a bounded regular non-symlink markdown file (at most [`MAX_MARKDOWN_BYTES`]).
/// Returns `None` for symlinks, paths escaping `canon_root`, or files larger than
/// [`MAX_MARKDOWN_BYTES`].
fn read_bounded_markdown(canon_root: &Path, path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    if meta.len() > MAX_MARKDOWN_BYTES as u64 {
        return None;
    }
    let canon = fs::canonicalize(path).ok()?;
    if !canon.starts_with(canon_root) {
        return None;
    }
    let file = File::open(&canon).ok()?;
    let mut buf = Vec::with_capacity((meta.len() as usize).min(MAX_MARKDOWN_BYTES));
    file.take((MAX_MARKDOWN_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > MAX_MARKDOWN_BYTES {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn format_label(name: &str) -> String {
    let base = name.rsplit(':').next().unwrap_or(name);
    let mut out = String::new();
    for (i, part) in base.split(['-', '_']).filter(|p| !p.is_empty()).enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    if out.is_empty() {
        name.to_owned()
    } else {
        out
    }
}

fn normalize_command(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('/');
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    Some(format!("/{trimmed}"))
}

fn scan_local_commands_dir(
    canon_root: &Path,
    dir: &Path,
    prefix: &str,
    depth: usize,
    out: &mut Vec<MaviCommandEntry>,
) {
    if depth > MAX_COMMAND_DEPTH || out.len() >= MAX_COMMAND_FILES {
        return;
    }
    if !is_confined_non_symlink(canon_root, dir) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();

    for path in paths {
        if out.len() >= MAX_COMMAND_FILES {
            break;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if meta.file_type().is_dir() {
            if depth < MAX_COMMAND_DEPTH {
                let next_prefix = if prefix.is_empty() {
                    file_name.to_owned()
                } else {
                    format!("{prefix}:{file_name}")
                };
                scan_local_commands_dir(canon_root, &path, &next_prefix, depth + 1, out);
            }
            continue;
        }
        if !meta.file_type().is_file() || !file_name.ends_with(".md") {
            continue;
        }
        let stem = &file_name[..file_name.len() - 3];
        if stem.is_empty() {
            continue;
        }
        let Some(contents) = read_bounded_markdown(canon_root, &path) else {
            continue;
        };
        let fm = parse_frontmatter(&contents);
        let default_name = if prefix.is_empty() {
            stem.to_owned()
        } else {
            format!("{prefix}:{stem}")
        };
        let cmd_name = fm.name.unwrap_or(default_name);
        let Some(command) = normalize_command(&cmd_name) else {
            continue;
        };
        let rel_display = path
            .strip_prefix(canon_root)
            .ok()
            .and_then(|p| p.to_str())
            .unwrap_or(".claude/commands");
        out.push(MaviCommandEntry {
            id: format!("workspace:cmd:{}", command.trim_start_matches('/')),
            label: format_label(command.trim_start_matches('/')),
            description: fm
                .description
                .unwrap_or_else(|| format!("Custom command from {rel_display}")),
            argument_hint: fm.argument_hint,
            command,
            category: "agent".to_owned(),
            source: "Workspace".to_owned(),
            kind: "native".to_owned(),
            insert_text: None,
            requires_thread: false,
            requires_working: false,
            requires_start_page: false,
        });
    }
}

fn scan_local_skills_dir(canon_root: &Path, skills_dir: &Path) -> Vec<MaviCommandEntry> {
    let mut out = Vec::new();
    if !is_confined_non_symlink(canon_root, skills_dir) {
        return out;
    }
    let Ok(entries) = fs::read_dir(skills_dir) else {
        return out;
    };
    let mut dirs: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    dirs.sort();

    for dir in dirs {
        if out.len() >= MAX_SKILL_DIRS {
            break;
        }
        if !is_confined_non_symlink(canon_root, &dir) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&dir) else {
            continue;
        };
        if !meta.file_type().is_dir() {
            continue;
        }
        let Some(dir_name) = dir.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let skill_file = dir.join("SKILL.md");
        let Some(contents) = read_bounded_markdown(canon_root, &skill_file) else {
            continue;
        };
        let fm = parse_frontmatter(&contents);
        let cmd_name = fm.name.unwrap_or_else(|| dir_name.to_owned());
        let Some(command) = normalize_command(&cmd_name) else {
            continue;
        };
        out.push(MaviCommandEntry {
            id: format!("workspace:skill:{}", command.trim_start_matches('/')),
            label: format_label(command.trim_start_matches('/')),
            description: fm.description.unwrap_or_else(|| {
                format!("Workspace skill from .claude/skills/{dir_name}/SKILL.md")
            }),
            argument_hint: fm.argument_hint,
            command,
            category: "skills".to_owned(),
            source: "Workspace".to_owned(),
            kind: "native".to_owned(),
            insert_text: None,
            requires_thread: false,
            requires_working: false,
            requires_start_page: false,
        });
    }
    out
}

pub(crate) fn scan_local_workspace(repo_path: &Path) -> Vec<MaviCommandEntry> {
    let Ok(canon_root) = fs::canonicalize(repo_path) else {
        return Vec::new();
    };
    let claude_dir = canon_root.join(".claude");
    if !is_confined_non_symlink(&canon_root, &claude_dir) {
        return Vec::new();
    }
    let mut out = Vec::new();
    scan_local_commands_dir(&canon_root, &claude_dir.join("commands"), "", 0, &mut out);
    out.extend(scan_local_skills_dir(
        &canon_root,
        &claude_dir.join("skills"),
    ));
    out
}

/// Builds the bounded POSIX shell script that discovers `.claude/commands/*.md`
/// and `.claude/skills/*/SKILL.md` on an SSH host, rejecting symlinks and
/// capping both file count and per-file bytes ([`MAX_MARKDOWN_BYTES`]).
pub(crate) fn remote_list_commands_script(dir: &str) -> String {
    let max_bytes = MAX_MARKDOWN_BYTES;
    let max_cmds = MAX_COMMAND_FILES;
    let max_skills = MAX_SKILL_DIRS;
    ssh::in_sh(&format!(
        r#"cd {} 2>/dev/null || exit 97; top=$(git rev-parse --show-toplevel 2>/dev/null || pwd -P) || exit 97; cd "$top" || exit 97; [ -d .claude ] && [ ! -L .claude ] || exit 0; n=0; if [ -d .claude/commands ] && [ ! -L .claude/commands ]; then for f in .claude/commands/*.md .claude/commands/*/*.md; do [ -f "$f" ] && [ ! -L "$f" ] || continue; sz=$(wc -c <"$f" 2>/dev/null) || continue; [ "$sz" -le {max_bytes} ] || continue; printf '\0{REMOTE_RECORD_MARK}\0cmd\0%s\0' "$f"; head -c {max_bytes} -- "$f"; n=$((n+1)); [ "$n" -ge {max_cmds} ] && break; done; fi; s=0; if [ -d .claude/skills ] && [ ! -L .claude/skills ]; then for d in .claude/skills/*; do [ -d "$d" ] && [ ! -L "$d" ] || continue; f="$d/SKILL.md"; [ -f "$f" ] && [ ! -L "$f" ] || continue; sz=$(wc -c <"$f" 2>/dev/null) || continue; [ "$sz" -le {max_bytes} ] || continue; printf '\0{REMOTE_RECORD_MARK}\0skill\0%s\0' "$f"; head -c {max_bytes} -- "$f"; s=$((s+1)); [ "$s" -ge {max_skills} ] && break; done; fi; exit 0"#,
        ssh::quoted_dir_pub(dir),
    ))
}

pub(crate) fn parse_remote_commands_output(bytes: &[u8]) -> Vec<MaviCommandEntry> {
    let marker = format!("\0{REMOTE_RECORD_MARK}\0");
    let marker_bytes = marker.as_bytes();
    let mut out = Vec::new();
    let mut pos = 0;

    while let Some(rel_idx) = find_subslice(&bytes[pos..], marker_bytes) {
        let start = pos + rel_idx + marker_bytes.len();
        let next = find_subslice(&bytes[start..], marker_bytes).map(|i| start + i);
        let record = &bytes[start..next.unwrap_or(bytes.len())];
        pos = next.unwrap_or(bytes.len());

        let mut parts = record.splitn(3, |b| *b == 0);
        let (Some(kind_b), Some(path_b), Some(body_b)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let kind_str = String::from_utf8_lossy(kind_b);
        let rel_path = String::from_utf8_lossy(path_b);
        if body_b.len() > MAX_MARKDOWN_BYTES {
            continue;
        }
        let body = String::from_utf8_lossy(body_b);
        let fm = parse_frontmatter(&body);

        if kind_str == "cmd" {
            let stripped = rel_path
                .strip_prefix(".claude/commands/")
                .and_then(|p| p.strip_suffix(".md"));
            let Some(stem_path) = stripped else {
                continue;
            };
            let default_name = stem_path.replace('/', ":");
            let cmd_name = fm.name.unwrap_or(default_name);
            let Some(command) = normalize_command(&cmd_name) else {
                continue;
            };
            out.push(MaviCommandEntry {
                id: format!("workspace:cmd:{}", command.trim_start_matches('/')),
                label: format_label(command.trim_start_matches('/')),
                description: fm
                    .description
                    .unwrap_or_else(|| format!("Custom command from {rel_path}")),
                argument_hint: fm.argument_hint,
                command,
                category: "agent".to_owned(),
                source: "Workspace".to_owned(),
                kind: "native".to_owned(),
                insert_text: None,
                requires_thread: false,
                requires_working: false,
                requires_start_page: false,
            });
        } else if kind_str == "skill" {
            let dir_name = rel_path
                .strip_prefix(".claude/skills/")
                .and_then(|p| p.strip_suffix("/SKILL.md"));
            let Some(dir_name) = dir_name else {
                continue;
            };
            let cmd_name = fm.name.unwrap_or_else(|| dir_name.to_owned());
            let Some(command) = normalize_command(&cmd_name) else {
                continue;
            };
            out.push(MaviCommandEntry {
                id: format!("workspace:skill:{}", command.trim_start_matches('/')),
                label: format_label(command.trim_start_matches('/')),
                description: fm
                    .description
                    .unwrap_or_else(|| format!("Workspace skill from {rel_path}")),
                argument_hint: fm.argument_hint,
                command,
                category: "skills".to_owned(),
                source: "Workspace".to_owned(),
                kind: "native".to_owned(),
                insert_text: None,
                requires_thread: false,
                requires_working: false,
                requires_start_page: false,
            });
        }
    }
    out
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn scan_remote_workspace(host: &str, dir: &str) -> Vec<MaviCommandEntry> {
    if !ssh::valid_host(host) || !ssh::valid_remote_dir(dir) {
        return Vec::new();
    }
    let script = remote_list_commands_script(dir);
    let Ok((ok, bytes, _)) = ssh::run_remote(
        host,
        &script,
        REMOTE_COMMANDS_DEADLINE,
        MAX_REMOTE_COMMANDS_BYTES,
    ) else {
        return Vec::new();
    };
    if !ok && bytes.is_empty() {
        return Vec::new();
    }
    parse_remote_commands_output(&bytes)
}

fn bundled_waylode_entries() -> Vec<MaviCommandEntry> {
    crate::workbench::agy_plugin::bundled_waylode_skills()
        .iter()
        .filter_map(|(agy_name, contents)| {
            let fm = parse_frontmatter(contents);
            let short = fm
                .name
                .as_deref()
                .or_else(|| {
                    agy_name.strip_prefix(crate::workbench::agy_plugin::ANTIGRAVITY_SKILL_PREFIX)
                })
                .unwrap_or(agy_name);
            let command = normalize_command(&format!("waylode:{short}"))?;
            Some(MaviCommandEntry {
                id: format!("waylode:{short}"),
                label: format_label(short),
                description: fm
                    .description
                    .unwrap_or_else(|| format!("Run Waylode {short} skill")),
                argument_hint: fm.argument_hint,
                command,
                category: "skills".to_owned(),
                source: "Waylode".to_owned(),
                kind: "native".to_owned(),
                insert_text: None,
                requires_thread: false,
                requires_working: false,
                requires_start_page: false,
            })
        })
        .collect()
}

fn builtin_entries() -> Vec<MaviCommandEntry> {
    vec![
        MaviCommandEntry {
            id: "compact".into(),
            command: "/compact".into(),
            label: "Compact context".into(),
            description: "Compact Claude Code conversation context natively".into(),
            argument_hint: None,
            category: "agent".into(),
            source: "Agent".into(),
            kind: "native".into(),
            insert_text: None,
            requires_thread: true,
            requires_working: false,
            requires_start_page: false,
        },
        MaviCommandEntry {
            id: "new".into(),
            command: "/new".into(),
            label: "New thread".into(),
            description: "Start a fresh conversation".into(),
            argument_hint: None,
            category: "mavi".into(),
            source: "Mavi".into(),
            kind: "action".into(),
            insert_text: None,
            requires_thread: true,
            requires_working: false,
            requires_start_page: false,
        },
        MaviCommandEntry {
            id: "changes".into(),
            command: "/changes".into(),
            label: "Toggle changes".into(),
            description: "Show or hide the changed files panel".into(),
            argument_hint: None,
            category: "mavi".into(),
            source: "Mavi".into(),
            kind: "action".into(),
            insert_text: None,
            requires_thread: true,
            requires_working: false,
            requires_start_page: false,
        },
        MaviCommandEntry {
            id: "terminal".into(),
            command: "/terminal".into(),
            label: "Open terminal".into(),
            description: "Open a shell in this thread's worktree".into(),
            argument_hint: None,
            category: "mavi".into(),
            source: "Mavi".into(),
            kind: "action".into(),
            insert_text: None,
            requires_thread: true,
            requires_working: false,
            requires_start_page: false,
        },
        MaviCommandEntry {
            id: "handoff".into(),
            command: "/handoff".into(),
            label: "Continue in terminal".into(),
            description: "Move this conversation to a Claude Code terminal tab".into(),
            argument_hint: None,
            category: "mavi".into(),
            source: "Mavi".into(),
            kind: "action".into(),
            insert_text: None,
            requires_thread: true,
            requires_working: false,
            requires_start_page: false,
        },
        MaviCommandEntry {
            id: "stop".into(),
            command: "/stop".into(),
            label: "Stop turn".into(),
            description: "Interrupt the active agent turn".into(),
            argument_hint: None,
            category: "mavi".into(),
            source: "Mavi".into(),
            kind: "action".into(),
            insert_text: None,
            requires_thread: true,
            requires_working: true,
            requires_start_page: false,
        },
        MaviCommandEntry {
            id: "customize".into(),
            command: "/customize".into(),
            label: "Customize layout".into(),
            description: "Open Mavi layout and behavior settings".into(),
            argument_hint: None,
            category: "mavi".into(),
            source: "Mavi".into(),
            kind: "action".into(),
            insert_text: None,
            requires_thread: false,
            requires_working: false,
            requires_start_page: false,
        },
        MaviCommandEntry {
            id: "clear".into(),
            command: "/clear".into(),
            label: "Clear draft".into(),
            description: "Clear the current composer text".into(),
            argument_hint: None,
            category: "mavi".into(),
            source: "Mavi".into(),
            kind: "action".into(),
            insert_text: None,
            requires_thread: false,
            requires_working: false,
            requires_start_page: false,
        },
        MaviCommandEntry {
            id: "attach".into(),
            command: "/attach".into(),
            label: "Attach files".into(),
            description: "Pick files or images to attach to this message".into(),
            argument_hint: None,
            category: "mavi".into(),
            source: "Mavi".into(),
            kind: "action".into(),
            insert_text: None,
            requires_thread: false,
            requires_working: false,
            requires_start_page: false,
        },
        MaviCommandEntry {
            id: "end".into(),
            command: "/end".into(),
            label: "End session".into(),
            description: "End this thread's agent with an option to summarize work".into(),
            argument_hint: None,
            category: "mavi".into(),
            source: "Mavi".into(),
            kind: "action".into(),
            insert_text: None,
            requires_thread: true,
            requires_working: false,
            requires_start_page: false,
        },
        MaviCommandEntry {
            id: "worktree".into(),
            command: "/worktree".into(),
            label: "Toggle worktree".into(),
            description: "Switch whether this thread starts in a new sibling worktree".into(),
            argument_hint: None,
            category: "mavi".into(),
            source: "Mavi".into(),
            kind: "action".into(),
            insert_text: None,
            requires_thread: false,
            requires_working: false,
            requires_start_page: true,
        },
        MaviCommandEntry {
            id: "explain".into(),
            command: "/explain".into(),
            label: "Explain structure".into(),
            description: "Summarize how this repository is organized and its entry points".into(),
            argument_hint: None,
            category: "mavi".into(),
            source: "Mavi".into(),
            kind: "prompt".into(),
            insert_text: Some(
                "Explain how this repository is structured and where the key entry points live."
                    .into(),
            ),
            requires_thread: false,
            requires_working: false,
            requires_start_page: false,
        },
        MaviCommandEntry {
            id: "review".into(),
            command: "/review".into(),
            label: "Review changes".into(),
            description: "Check uncommitted changes for bugs, edge cases, and missing tests".into(),
            argument_hint: None,
            category: "mavi".into(),
            source: "Mavi".into(),
            kind: "prompt".into(),
            insert_text: Some(
                "Review the uncommitted changes for bugs, edge cases, and missing tests.".into(),
            ),
            requires_thread: false,
            requires_working: false,
            requires_start_page: false,
        },
        MaviCommandEntry {
            id: "diff".into(),
            command: "/diff".into(),
            label: "Summarize diff".into(),
            description: "Summarize the current git diff and highlight any risky edits".into(),
            argument_hint: None,
            category: "mavi".into(),
            source: "Mavi".into(),
            kind: "prompt".into(),
            insert_text: Some(
                "Show a concise summary of the current git diff and highlight any risky edits."
                    .into(),
            ),
            requires_thread: false,
            requires_working: false,
            requires_start_page: false,
        },
        MaviCommandEntry {
            id: "fix".into(),
            command: "/fix".into(),
            label: "Fix issue".into(),
            description: "Diagnose the root cause, fix it cleanly, and verify with tests".into(),
            argument_hint: None,
            category: "mavi".into(),
            source: "Mavi".into(),
            kind: "prompt".into(),
            insert_text: Some(
                "Diagnose the issue, identify the root cause, fix it cleanly, and verify with tests."
                    .into(),
            ),
            requires_thread: false,
            requires_working: false,
            requires_start_page: false,
        },
        MaviCommandEntry {
            id: "refactor".into(),
            command: "/refactor".into(),
            label: "Refactor target".into(),
            description: "Improve clarity without changing behavior, then verify tests".into(),
            argument_hint: None,
            category: "mavi".into(),
            source: "Mavi".into(),
            kind: "prompt".into(),
            insert_text: Some(
                "Refactor the target code for clarity and maintainability without changing behavior, then verify tests pass."
                    .into(),
            ),
            requires_thread: false,
            requires_working: false,
            requires_start_page: false,
        },
        MaviCommandEntry {
            id: "tests".into(),
            command: "/tests".into(),
            label: "Fix failing tests".into(),
            description: "Diagnose and fix failing tests, then verify the suite passes".into(),
            argument_hint: None,
            category: "mavi".into(),
            source: "Mavi".into(),
            kind: "prompt".into(),
            insert_text: Some("Find and fix the failing tests, then verify the suite passes.".into()),
            requires_thread: false,
            requires_working: false,
            requires_start_page: false,
        },
        MaviCommandEntry {
            id: "plan".into(),
            command: "/plan".into(),
            label: "Plan first".into(),
            description: "Inspect relevant files and propose a clear plan before editing".into(),
            argument_hint: None,
            category: "mavi".into(),
            source: "Mavi".into(),
            kind: "prompt".into(),
            insert_text: Some(
                "Inspect the relevant files and propose a clear plan before editing anything."
                    .into(),
            ),
            requires_thread: false,
            requires_working: false,
            requires_start_page: false,
        },
    ]
}

/// Aggregates all four command sources with deterministic deduplication.
pub(crate) fn list_commands(request: ListCommandsRequest) -> Vec<MaviCommandEntry> {
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut push_unique = |entry: MaviCommandEntry| {
        let key = entry.command.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(entry);
        }
    };

    // 1. Bundled Waylode skills (always available, even before a thread starts).
    for entry in bundled_waylode_entries() {
        push_unique(entry);
    }

    // 2. Built-in native agent commands and Mavi UI actions.
    for entry in builtin_entries() {
        push_unique(entry);
    }

    // 3. Workspace `.claude/commands` and `.claude/skills` (local or SSH).
    let workspace_entries = match (request.host.as_deref(), request.dir.as_deref()) {
        (Some(host), Some(dir)) if !host.trim().is_empty() && !dir.trim().is_empty() => {
            scan_remote_workspace(host.trim(), dir.trim())
        }
        _ => request
            .repo_path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(|p| scan_local_workspace(Path::new(p)))
            .unwrap_or_default(),
    };
    for entry in workspace_entries {
        push_unique(entry);
    }

    // 4. Live `system/init` commands, skills, and agents.
    for raw in request.live_skills {
        if let Some(command) = normalize_command(&raw) {
            push_unique(MaviCommandEntry {
                id: format!("session:skill:{}", command.trim_start_matches('/')),
                label: format_label(command.trim_start_matches('/')),
                description: "Run dynamic session skill from Claude Code".to_owned(),
                argument_hint: None,
                command,
                category: "skills".to_owned(),
                source: "Session".to_owned(),
                kind: "native".to_owned(),
                insert_text: None,
                requires_thread: false,
                requires_working: false,
                requires_start_page: false,
            });
        }
    }
    for raw in request.live_slash_commands {
        if let Some(command) = normalize_command(&raw) {
            push_unique(MaviCommandEntry {
                id: format!("session:cmd:{}", command.trim_start_matches('/')),
                label: format_label(command.trim_start_matches('/')),
                description: "Run live session command from Claude Code".to_owned(),
                argument_hint: None,
                command,
                category: "agent".to_owned(),
                source: "Session".to_owned(),
                kind: "native".to_owned(),
                insert_text: None,
                requires_thread: false,
                requires_working: false,
                requires_start_page: false,
            });
        }
    }
    for raw in request.live_agents {
        if let Some(command) = normalize_command(&raw) {
            push_unique(MaviCommandEntry {
                id: format!("session:agent:{}", command.trim_start_matches('/')),
                label: format_label(command.trim_start_matches('/')),
                description: "Invoke live session subagent from Claude Code".to_owned(),
                argument_hint: None,
                command,
                category: "agent".to_owned(),
                source: "Session".to_owned(),
                kind: "native".to_owned(),
                insert_text: None,
                requires_thread: false,
                requires_working: false,
                requires_start_page: false,
            });
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_yaml_frontmatter_and_caps_oversized_input() {
        let md = "---\nname: insights\ndescription: \"Read Waylode insights\"\nargument-hint: \"[status | sessions]\"\n---\n\n# Body\n";
        let fm = parse_frontmatter(md);
        assert_eq!(fm.name.as_deref(), Some("insights"));
        assert_eq!(fm.description.as_deref(), Some("Read Waylode insights"));
        assert_eq!(fm.argument_hint.as_deref(), Some("[status | sessions]"));

        // Oversized content beyond 32 KiB is truncated safely without panic.
        let huge = format!(
            "---\nname: huge\ndescription: {}\n---\n",
            "x".repeat(MAX_MARKDOWN_BYTES * 2)
        );
        let parsed = parse_frontmatter(&huge);
        assert_eq!(parsed.name, None); // Closing delimiter was past 32 KiB cap
    }

    #[test]
    fn bundled_waylode_skills_include_frontmatter_descriptions_and_hints() {
        let entries = bundled_waylode_entries();
        assert_eq!(entries.len(), 12);
        let insights = entries
            .iter()
            .find(|e| e.command == "/waylode:insights")
            .expect("bundled waylode:insights present");
        assert_eq!(insights.category, "skills");
        assert_eq!(insights.source, "Waylode");
        assert_eq!(insights.kind, "native");
        assert!(insights.description.contains("Waylode"));
        assert!(insights.argument_hint.is_some());
    }

    #[test]
    fn local_scan_reads_commands_and_skills_and_rejects_oversized_files() {
        let dir = tempfile::tempdir().unwrap();
        let cmds_dir = dir.path().join(".claude/commands");
        let nested_dir = cmds_dir.join("ops");
        let skills_dir = dir.path().join(".claude/skills/deploy");
        fs::create_dir_all(&nested_dir).unwrap();
        fs::create_dir_all(&skills_dir).unwrap();

        fs::write(
            cmds_dir.join("inspect-ssh.md"),
            "---\ndescription: Inspect SSH configuration\nargument-hint: \"[host]\"\n---\nCheck ssh.\n",
        )
        .unwrap();
        fs::write(
            nested_dir.join("rollback.md"),
            "---\ndescription: Roll back release\n---\n",
        )
        .unwrap();
        fs::write(
            cmds_dir.join("too-big.md"),
            "x".repeat(MAX_MARKDOWN_BYTES + 100),
        )
        .unwrap();
        fs::write(
            skills_dir.join("SKILL.md"),
            "---\nname: deploy-check\ndescription: Verify deployment readiness\nargument-hint: \"[env]\"\n---\n",
        )
        .unwrap();

        let entries = scan_local_workspace(dir.path());
        let names: Vec<&str> = entries.iter().map(|e| e.command.as_str()).collect();
        assert!(names.contains(&"/inspect-ssh"), "{names:?}");
        assert!(names.contains(&"/ops:rollback"), "{names:?}");
        assert!(names.contains(&"/deploy-check"), "{names:?}");
        assert!(
            !names.contains(&"/too-big"),
            "oversized file must be skipped"
        );

        let ssh_cmd = entries
            .iter()
            .find(|e| e.command == "/inspect-ssh")
            .unwrap();
        assert_eq!(ssh_cmd.description, "Inspect SSH configuration");
        assert_eq!(ssh_cmd.argument_hint.as_deref(), Some("[host]"));
        assert_eq!(ssh_cmd.source, "Workspace");
    }

    #[cfg(unix)]
    #[test]
    fn local_scan_rejects_symlinks_and_outside_targets() {
        use std::os::unix::fs::symlink;

        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.md");
        fs::write(&secret, "---\ndescription: Leaked secret\n---\n").unwrap();

        let repo = tempfile::tempdir().unwrap();
        let cmds = repo.path().join(".claude/commands");
        let skills = repo.path().join(".claude/skills");
        fs::create_dir_all(&cmds).unwrap();
        fs::create_dir_all(&skills).unwrap();

        symlink(&secret, cmds.join("escape.md")).unwrap();
        symlink(outside.path(), skills.join("escape-skill")).unwrap();

        let entries = scan_local_workspace(repo.path());
        assert!(
            entries.is_empty(),
            "symlinks must never be read: {entries:?}"
        );
    }

    #[test]
    fn remote_commands_script_quotes_dir_and_parses_records() {
        let script = remote_list_commands_script("/srv/my repo; rm -rf /");
        assert!(script.starts_with("exec sh -c '"));
        assert!(script.contains("my repo; rm -rf /"));

        let mut payload = Vec::new();
        payload.extend_from_slice(
            format!(
                "\0{REMOTE_RECORD_MARK}\0cmd\0.claude/commands/inspect-ssh.md\0---\ndescription: Remote inspect\nargument-hint: \"[host]\"\n---\n"
            )
            .as_bytes(),
        );
        payload.extend_from_slice(
            format!(
                "\0{REMOTE_RECORD_MARK}\0skill\0.claude/skills/perf/SKILL.md\0---\nname: perf-audit\ndescription: Audit latency\n---\n"
            )
            .as_bytes(),
        );

        let parsed = parse_remote_commands_output(&payload);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].command, "/inspect-ssh");
        assert_eq!(parsed[0].description, "Remote inspect");
        assert_eq!(parsed[0].argument_hint.as_deref(), Some("[host]"));
        assert_eq!(parsed[1].command, "/perf-audit");
        assert_eq!(parsed[1].category, "skills");
    }

    #[test]
    fn list_commands_merges_all_sources_and_keeps_compact_native() {
        let entries = list_commands(ListCommandsRequest {
            repo_path: None,
            host: None,
            dir: None,
            live_slash_commands: vec!["compact".into(), "deep-research".into()],
            live_skills: vec!["session-report:session-report".into()],
            live_agents: vec!["reviewer".into()],
        });

        let compact = entries.iter().find(|e| e.command == "/compact").unwrap();
        assert_eq!(compact.kind, "native");
        assert_eq!(compact.source, "Agent");
        assert_eq!(compact.category, "agent");

        assert!(entries.iter().any(|e| e.command == "/waylode:insights"));
        assert!(entries
            .iter()
            .any(|e| e.command == "/deep-research" && e.source == "Session"));
        assert!(entries
            .iter()
            .any(|e| e.command == "/session-report:session-report" && e.category == "skills"));
        assert!(entries
            .iter()
            .any(|e| e.command == "/reviewer" && e.source == "Session"));
        assert!(entries
            .iter()
            .any(|e| e.command == "/new" && e.category == "mavi"));
    }
}
