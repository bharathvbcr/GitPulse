// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Decisions of the compiler cache that need nothing beyond `std`, so they can
//! be tested without building Waylode:
//! `rustc --test --edition 2021 src-tauri/src/build_cache/rules.rs`.

use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

/// The proc-macros a result may depend on, at the versions whose source was read
/// and found to take nothing but its input (`clap_derive` also reads
/// `CARGO_PKG_*`, which the key holds). Another version is not on the list.
pub const PURE_PROC_MACROS: &[(&str, &[&str])] = &[
    ("async_trait", &["0.1.92"]),
    ("bytemuck_derive", &["1.12.0", "1.12.1"]),
    ("clap_derive", &["4.6.7"]),
    ("derive_more_impl", &["2.1.1"]),
    ("futures_macro", &["0.3.34"]),
    ("num_derive", &["0.4.2"]),
    ("pin_project_internal", &["1.2.0"]),
    ("serde_derive", &["1.0.229", "1.0.230"]),
    ("thiserror_impl", &["1.0.69", "2.0.20", "2.0.21"]),
    ("tokio_macros", &["2.7.2"]),
    ("tracing_attributes", &["0.1.31", "0.1.32"]),
    (
        "zerocopy_derive",
        &["0.7.35", "0.8.56", "0.8.57", "0.8.59", "0.8.62", "0.8.66"],
    ),
];

fn listed_versions(crate_name: &str) -> Option<&'static [&'static str]> {
    PURE_PROC_MACROS
        .iter()
        .find(|(name, _)| *name == crate_name)
        .map(|(_, versions)| *versions)
}

/// True when the name is on the list at all.
pub fn is_listed(crate_name: &str) -> bool {
    listed_versions(crate_name).is_some()
}

/// True when every one of `sources` (the macro's dep-info) lies in one package
/// folder under `registry_src` that is this crate at a listed version.
pub fn from_inspected_package(crate_name: &str, sources: &[String], registry_src: &Path) -> bool {
    let Some(versions) = listed_versions(crate_name) else {
        return false;
    };
    let Ok(root) = std::fs::canonicalize(registry_src) else {
        return false;
    };
    let mut package: Option<String> = None;
    for source in sources {
        let Ok(file) = std::fs::canonicalize(source) else {
            return false;
        };
        let Ok(relative) = file.strip_prefix(&root) else {
            return false;
        };
        // `<index>/<name>-<version>/...`
        let Some(Component::Normal(folder)) = relative.components().nth(1) else {
            return false;
        };
        let folder = folder.to_string_lossy().replace('-', "_");
        if package.as_ref().is_some_and(|seen| *seen != folder) {
            return false;
        }
        package = Some(folder);
    }
    package.is_some_and(|folder| {
        versions
            .iter()
            .any(|version| folder == format!("{crate_name}_{version}"))
    })
}

/// The worktree `cwd` is in, found on disk, so that the wrapper (run once per
/// crate) does not start git to ask. The nearest `.git` decides: a repository
/// folder with `HEAD` and `objects`, or a `gitdir:` file whose target has a
/// `HEAD`. Anything else there means no root, never one further up.
pub fn worktree_root(cwd: &Path) -> Option<PathBuf> {
    let (dir, git) = cwd
        .ancestors()
        .map(|dir| (dir, dir.join(".git")))
        .find(|(_, git)| git.symlink_metadata().is_ok())?;
    is_git_entry(&git).then(|| dir.to_path_buf())
}

fn is_git_entry(git: &Path) -> bool {
    if git.is_dir() {
        return git.join("HEAD").is_file() && git.join("objects").is_dir();
    }
    let Ok(text) = std::fs::read_to_string(git) else {
        return false;
    };
    text.strip_prefix("gitdir:")
        .map(str::trim)
        .filter(|target| !target.is_empty())
        .zip(git.parent())
        .is_some_and(|(target, dir)| dir.join(target).join("HEAD").is_file())
}

/// The dependencies one line of rustc's dep-info names, after `target: `.
/// rustc escapes a space in a path and nothing else: every other backslash,
/// `#`, `:` and `$` is part of the name, as in `C:\a` and `\\?\C:\a`.
pub fn dep_rule_words(line: &str) -> Vec<String> {
    let separator = line
        .char_indices()
        .find(|(at, c)| *c == ':' && matches!(line[at + 1..].chars().next(), None | Some(' ')));
    let Some((at, _)) = separator else {
        return Vec::new();
    };
    let mut words = Vec::new();
    let mut word = String::new();
    let mut rest = line[at + 1..].chars().peekable();
    while let Some(c) = rest.next() {
        match c {
            ' ' => words.push(std::mem::take(&mut word)),
            '\\' if rest.peek() == Some(&' ') => word.extend(rest.next()),
            _ => word.push(c),
        }
    }
    words.push(word);
    words.retain(|word| !word.is_empty());
    words
}

/// What a text is, for telling where a path in it ends.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Text {
    /// A rule of a dep-info file: a space ends a path, `\ ` is part of its name.
    DepRule,
    /// A value or a message, where a space may be part of a name.
    Value,
}

fn starts_a_path(before: &str, text: Text) -> bool {
    if text == Text::DepRule && before.ends_with("\\ ") {
        return false;
    }
    let Some(last) = before.chars().next_back() else {
        return true;
    };
    if last.is_whitespace() || "\"'`=:;,([{<>|@".contains(last) || before.ends_with("://") {
        return true;
    }
    // The end of a terminal colour code.
    let colour = before.strip_suffix('m').is_some_and(|code| {
        code.trim_end_matches(|c: char| c.is_ascii_digit() || c == ';')
            .ends_with("\u{1b}[")
    });
    if colour {
        return true;
    }
    ["-I", "-L", "-F"].iter().any(|flag| {
        before.strip_suffix(flag).is_some_and(|head| {
            head.chars()
                .next_back()
                .is_none_or(|c| c.is_whitespace() || "\"'=,".contains(c))
        })
    })
}

fn ends_a_path(after: &str, text: Text) -> bool {
    if text == Text::DepRule && after.starts_with("\\ ") {
        return false;
    }
    after.chars().next().is_none_or(|c| {
        "/\\\n\r\t\u{1b}\"'`=:;,)]}<>|".contains(c) || (c == ' ' && text == Text::DepRule)
    })
}

/// Rewrites every path in `input` that is one of the `from`s or lies under one,
/// in one pass: at each place the longest `from` that fits wins, and what was
/// written is not read again. A pair that maps a folder to itself keeps the
/// folder from being rewritten as part of a shorter one.
pub fn replace_prefixes(input: &str, replacements: &[(&str, &str)], text: Text) -> String {
    let pairs = || replacements.iter().filter(|(from, _)| !from.is_empty());
    let mut out = String::with_capacity(input.len());
    let (mut copied, mut searched) = (0, 0);
    while let Some(at) = pairs()
        .filter_map(|(from, _)| input[searched..].find(from).map(|at| searched + at))
        .min()
    {
        let rest = &input[at..];
        let hit = pairs()
            .filter(|(from, _)| {
                rest.strip_prefix(from)
                    .is_some_and(|after| ends_a_path(after, text))
            })
            .max_by_key(|(from, _)| from.len())
            .filter(|_| starts_a_path(&input[..at], text));
        match hit {
            Some((from, to)) => {
                out.push_str(&input[copied..at]);
                out.push_str(to);
                copied = at + from.len();
                searched = copied;
            }
            None => searched = at + rest.chars().next().map_or(1, char::len_utf8),
        }
    }
    out.push_str(&input[copied..]);
    out
}

/// Dep-info with its paths rewritten, `replacements` given as plain paths: a
/// rule writes a space as `\ `, and an `# env-dep:` value doubles backslashes.
/// Of the env-dep lines, only those `env_keys` names are rewritten.
pub fn rewrite_dep_info(input: &str, replacements: &[(&str, &str)], env_keys: &[&str]) -> String {
    input
        .split_inclusive('\n')
        .map(|line| {
            let env = line.strip_prefix("# env-dep:");
            let kept = env.is_some_and(|entry| {
                let key = entry.split('=').next().unwrap_or_default();
                !env_keys.contains(&key.trim())
            });
            if kept {
                return line.to_string();
            }
            let spell = |path: &str| {
                if env.is_some() {
                    path.replace('\\', "\\\\")
                        .replace('\n', "\\n")
                        .replace('\r', "\\r")
                } else {
                    path.replace(' ', "\\ ")
                }
            };
            let spelled: Vec<(String, String)> = replacements
                .iter()
                .map(|(from, to)| (spell(from), spell(to)))
                .collect();
            let spelled: Vec<(&str, &str)> = spelled
                .iter()
                .map(|(from, to)| (from.as_str(), to.as_str()))
                .collect();
            let text = if env.is_some() {
                Text::Value
            } else {
                Text::DepRule
            };
            replace_prefixes(line, &spelled, text)
        })
        .collect()
}

/// The folder cargo builds one profile into, when `out_dir` is a unit's output
/// folder under it: `<profile>/deps`, or `<profile>/build/<pkg>/<hash>/out`.
pub fn profile_dir(out_dir: &Path) -> Option<&Path> {
    if out_dir.file_name() == Some(OsStr::new("deps")) {
        return out_dir.parent();
    }
    let build = out_dir.ancestors().nth(3)?;
    (out_dir.file_name() == Some(OsStr::new("out"))
        && build.file_name() == Some(OsStr::new("build")))
    .then(|| build.parent())
    .flatten()
}

/// Whether `written` begins with one of `folders` as spelled, up to a separator.
pub fn spelled_under(written: &str, folders: &[&str]) -> bool {
    folders.iter().any(|folder| {
        !folder.is_empty()
            && written
                .strip_prefix(folder)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '\\']))
    })
}

/// Whether a dependency outside the checkout was reached from it: `written`, the
/// path as rustc put it in the dep-info, is relative, or passes through one of
/// `folders` (the checkout's) on its way out by `..` or a link. Another checkout
/// means another file by the same words, so a result that read one is not
/// stored. A path that never enters them names the same file everywhere.
pub fn reached_from(written: &Path, folders: &[&Path]) -> bool {
    written.is_relative()
        || written.ancestors().any(|step| {
            std::fs::canonicalize(step)
                .is_ok_and(|real| folders.iter().any(|folder| real.starts_with(folder)))
        })
}

/// Whether `written` goes through a link on its way to a file inside `folder`
/// (resolved). Before the path is inside the folder, a link that only spells the
/// folder or one of its parents does not count. From there on every link does.
pub fn passes_a_link(written: &Path, folder: &Path) -> bool {
    let steps: Vec<&Path> = written.ancestors().collect();
    let mut inside = false;
    for step in steps.into_iter().rev() {
        let real = std::fs::canonicalize(step).ok();
        let spells_folder = real.as_ref().is_some_and(|real| folder.starts_with(real));
        if std::fs::symlink_metadata(step).is_ok_and(|meta| meta.file_type().is_symlink())
            && (inside || !spells_folder)
        {
            return true;
        }
        inside |= real.is_some_and(|real| real.starts_with(folder));
    }
    false
}

/// rustc's arguments with every codegen option as `-C`, `name=value`, its name
/// spelled with `-` as rustc reads it, so that one set of rules reads all of
/// them. `None` when a short option is one this does not know completely, such
/// as several run together (`-gC…`): the compile is then rustc's alone.
pub fn split_options(args: &[String]) -> Option<Vec<String>> {
    let mut out = Vec::with_capacity(args.len());
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let codegen = match arg.as_str() {
            "-C" | "--codegen" => Some(args.next()?.as_str()),
            _ => arg
                .strip_prefix("--codegen=")
                .or_else(|| arg.strip_prefix("-C")),
        };
        if let Some(option) = codegen {
            out.push("-C".to_string());
            out.push(match option.split_once('=') {
                Some((name, value)) => format!("{}={value}", name.replace('_', "-")),
                None => option.replace('_', "-"),
            });
            continue;
        }
        out.push(arg.clone());
        let short = arg.strip_prefix('-').filter(|rest| !rest.starts_with('-'));
        match short.and_then(|rest| rest.chars().next()) {
            // These take a value, attached or next. `-Z` is refused later.
            Some('L' | 'l' | 'A' | 'W' | 'D' | 'F' | 'Z') => {
                if arg.len() == 2 {
                    out.extend(args.next().cloned());
                }
            }
            Some(_) if !matches!(arg.as_str(), "-g" | "-O" | "-v" | "-V" | "-vV") => return None,
            _ => {}
        }
    }
    Some(out)
}

/// The codegen options in [`split_options`]' output, as `(name, value)`.
fn codegen_options(flags: &[String]) -> impl Iterator<Item = (&str, &str)> {
    flags
        .windows(2)
        .filter(|pair| pair[0] == "-C")
        .map(|pair| pair[1].split_once('=').unwrap_or((&pair[1], "")))
}

/// Whether a codegen option of [`split_options`] makes the compile one that is
/// never cached: it is incremental, or records or reads a profile.
pub fn is_uncacheable_codegen_flag(option: &str) -> bool {
    let name = option.split('=').next().unwrap_or_default();
    matches!(
        name,
        "incremental"
            | "instrument-coverage"
            | "profile-generate"
            | "profile-use"
            | "profile-sample-use"
    )
}

/// Whether a proc-macro is linked by a linker, or with arguments, of the
/// build's own choosing. What those name is not part of the key.
pub fn links_a_proc_macro_its_own_way(flags: &[String]) -> bool {
    let is_macro = |types: &str| types.split(',').any(|t| t == "proc-macro");
    let proc_macro = flags
        .windows(2)
        .any(|pair| pair[0] == "--crate-type" && is_macro(&pair[1]))
        || flags
            .iter()
            .any(|flag| flag.strip_prefix("--crate-type=").is_some_and(is_macro));
    proc_macro
        && codegen_options(flags)
            .any(|(name, _)| matches!(name, "linker" | "link-arg" | "link-args"))
}

/// The cache folder a variable names. It has to be absolute.
pub fn absolute_cache_dir(value: &str) -> Result<PathBuf, String> {
    let dir = PathBuf::from(value);
    if dir.is_absolute() {
        Ok(dir)
    } else {
        Err(format!(
            "the compiler cache folder {value:?} is not absolute"
        ))
    }
}

/// What one cargo configuration file says that matters here.
#[derive(Debug, Default)]
pub struct CargoConfig {
    pub rustc_wrapper: Option<String>,
    pub include: Vec<String>,
}

/// A wrapper as cargo would run it: a relative path starts at `base`, a bare
/// name is found in the absolute folders of `path_var`. `None` when that leaves
/// nothing that does not depend on the folder the compiler happens to run in.
fn program(value: &str, base: Option<&Path>, path_var: Option<&OsStr>) -> Option<PathBuf> {
    let path = Path::new(value);
    if path.is_absolute() {
        return Some(path.to_path_buf());
    }
    if value.contains(std::path::is_separator) {
        return base.map(|base| base.join(path));
    }
    std::env::split_paths(path_var?)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| {
            let exe = cfg!(windows).then(|| dir.join(format!("{value}.exe")));
            exe.into_iter().chain([dir.join(value)])
        })
        .find(|file| file.is_file())
}

/// The folder cargo was started in, as far as it can be known: the shell's
/// `PWD`, with links resolved because cargo goes up the physical path. Not one
/// that is missing, relative, or inside cargo's home.
fn started_in(pwd: Option<&Path>, cargo_home: Option<&Path>) -> Option<PathBuf> {
    let pwd = pwd.filter(|dir| dir.is_absolute() && dir.is_dir())?;
    let real = std::fs::canonicalize(pwd).ok()?;
    let inside = cargo_home
        .and_then(|home| std::fs::canonicalize(home).ok())
        .is_some_and(|home| real.starts_with(home));
    (!inside).then_some(real)
}

fn in_config(
    file: &Path,
    read: &dyn Fn(&Path) -> Option<CargoConfig>,
    depth: usize,
) -> Option<(String, PathBuf)> {
    let config = read(file)?;
    if let Some(value) = config.rustc_wrapper {
        // Cargo reads a relative path from above the `.cargo` folder.
        let base = file.parent().and_then(Path::parent)?.to_path_buf();
        return Some((value, base));
    }
    if depth == 0 {
        return None;
    }
    // A later include overrides an earlier one.
    config
        .include
        .iter()
        .rev()
        .find_map(|name| in_config(&file.parent()?.join(name), read, depth - 1))
}

/// The compiler wrapper the person chose for this build, looked up where cargo
/// looks and nowhere else: `CARGO_BUILD_RUSTC_WRAPPER`, else
/// `build.rustc-wrapper` in `.cargo/config` or `config.toml` from `pwd` upwards,
/// `cargo_home` last. An empty value means "none". One that is this cache is
/// ignored.
///
/// Only the folders cargo itself reads are searched.
pub fn persons_wrapper(
    env_value: Option<OsString>,
    pwd: Option<&Path>,
    cargo_home: Option<&Path>,
    path_var: Option<&OsStr>,
    read: &dyn Fn(&Path) -> Option<CargoConfig>,
) -> Option<PathBuf> {
    let start = started_in(pwd, cargo_home);
    let (value, base) = match env_value {
        Some(value) => (value.to_str()?.to_string(), start),
        None => start
            .iter()
            .flat_map(|start| start.ancestors())
            .map(|dir| dir.join(".cargo"))
            .filter(|dir| Some(dir.as_path()) != cargo_home)
            .chain(cargo_home.map(Path::to_path_buf))
            .find_map(|dir| {
                let old = dir.join("config");
                let file = if old.is_file() {
                    old
                } else {
                    dir.join("config.toml")
                };
                in_config(&file, read, 8)
            })
            .map(|(value, base)| (value, Some(base)))?,
    };
    if value.is_empty() {
        return None;
    }
    let wrapper = program(&value, base.as_deref(), path_var)?;
    let ours = wrapper
        .file_stem()
        .is_some_and(|stem| stem.to_string_lossy().starts_with("waylode-rustc"));
    (!ours).then_some(wrapper)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;

    pub(crate) fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cc-rules-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(&dir).unwrap()
    }

    fn source(path: PathBuf) -> String {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "// macro").unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn only_an_inspected_registry_package_is_pure() {
        let root = folder("registry");
        let registry = root.join("registry/src");
        let index = registry.join("index.crates.io-1");
        let file = |package: &str| source(index.join(package).join("src/lib.rs"));
        let pure =
            |name: &str, sources: &[String]| from_inspected_package(name, sources, &registry);

        assert!(pure("serde_derive", &[file("serde_derive-1.0.229")]));
        assert!(pure("thiserror_impl", &[file("thiserror-impl-2.0.20")]));
        assert!(!pure("paste", &[file("paste-1.0.15")]), "not on the list");
        assert!(!pure("strum_macros", &[file("strum_macros-0.28.0")]));
        assert!(
            !pure("serde_derive", &[file("serde_derive-9.0.0")]),
            "not read"
        );
        let own = source(root.join("work/serde_derive-1.0.229/src/lib.rs"));
        assert!(
            !pure("serde_derive", std::slice::from_ref(&own)),
            "a workspace's own"
        );
        assert!(!pure("serde_derive", &[file("serde_derive-1.0.229"), own]));
        assert!(!pure("serde_derive", &[]));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_worktree_root_is_the_nearest_folder_git_would_name() {
        let root = folder("worktree");
        let write = |path: &str, text: &str| put(&root.join(path), text);
        let dir = |path: &str| fs::create_dir_all(root.join(path)).unwrap();
        write("main/.git/HEAD", "ref: refs/heads/main");
        dir("main/.git/objects");
        write("main/.git/worktrees/lane/HEAD", "ref: refs/heads/lane");
        write("main/lane/.git", "gitdir: ../.git/worktrees/lane\n");
        write("main/half/.git/HEAD", "ref: refs/heads/main");
        write("main/broken/.git", "gitdir: ../nowhere");
        write("main/junk/.git", "not a pointer");
        for path in ["main/crates/a", "main/lane/src", "main/empty/.git"] {
            dir(path);
        }
        let at = |path: &str| worktree_root(&root.join(path));
        assert_eq!(at("main"), Some(root.join("main")));
        assert_eq!(at("main/crates/a"), Some(root.join("main")));
        assert_eq!(at("main/lane/src"), Some(root.join("main/lane")));
        for bad in ["main/empty", "main/half", "main/broken", "main/junk"] {
            assert_eq!(at(bad), None, "{bad}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_file_reached_from_the_checkout_is_told_from_an_absolute_one() {
        let root = folder("reached");
        let checkout = root.join("x/a/wt");
        fs::create_dir_all(checkout.join("src")).unwrap();
        put(&root.join("x/a/data.txt"), "beside");
        put(&root.join("shared/data.txt"), "for all");
        let reached = |written: &Path| reached_from(written, &[&checkout]);
        // The forms rustc writes into dep-info, none of them normalised.
        assert!(reached(Path::new("src/../../data.txt")), "relative");
        // Text, as `env!` and `concat!` make it: joining onto the `\\?\` form
        // Windows resolves to would take the `..` out.
        let plain = checkout.to_str().unwrap().trim_start_matches(r"\\?\");
        assert!(
            reached(Path::new(&format!("{plain}/src/../../data.txt"))),
            "`..` from inside"
        );
        #[cfg(windows)]
        {
            assert!(reached(Path::new(r"\data.txt")), "no drive");
            assert!(reached(Path::new("C:data.txt")), "no root");
            assert!(
                reached(&PathBuf::from(format!(
                    r"{}\..\data.txt",
                    checkout.display()
                ))),
                "`..` after a verbatim checkout"
            );
            assert!(
                !reached(Path::new(r"Q:\elsewhere\data.txt")),
                "another drive"
            );
        }
        assert!(!reached(&root.join("shared/data.txt")), "absolute");
        assert!(!reached(&root.join("x/a/data.txt")), "absolute, beside it");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&checkout, root.join("alias")).unwrap();
            assert!(reached(&root.join("alias/../data.txt")), "through an alias");
            std::os::unix::fs::symlink(root.join("shared"), checkout.join("out")).unwrap();
            assert!(
                reached(&checkout.join("out/data.txt")),
                "a link in the checkout"
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dep_info_keeps_every_backslash_but_the_one_before_a_space() {
        let words = |line: &str| dep_rule_words(line);
        assert_eq!(
            words(r"\\?\C:\t\x.dll: \\?\C:\reg\serde_derive-1.0.229\src/lib.rs"),
            [r"\\?\C:\reg\serde_derive-1.0.229\src/lib.rs"]
        );
        assert_eq!(
            words(r"C:\My\ Work\t\x.rmeta: C:\My\ Work\src\#a.rs \\server\share\b$$.txt"),
            [r"C:\My Work\src\#a.rs", r"\\server\share\b$$.txt"]
        );
        // A backslash in a name, before a space in it.
        assert_eq!(words(r"/t/x: /w/a\\ b d/a:b"), [r"/w/a\ b", "d/a:b"]);
        assert!(words(r"C:\t\x.rs:").is_empty(), "a phony rule");
    }

    #[test]
    fn a_restore_rewrites_paths_as_dep_info_spells_them() {
        let text = "/a b/wt/t/x: /a b/wt/s.rs\n".replace("a b", r"a\ b")
            + "/o/x: /a\\ b/wt\\ 2/s.rs\n# env-dep:DIR=/a b/wt\n";
        assert_eq!(
            rewrite_dep_info(&text, &[("/a b/wt", "/c d/wt")], &["DIR"]),
            "/c\\ d/wt/t/x: /c\\ d/wt/s.rs\n/o/x: /a\\ b/wt\\ 2/s.rs\n# env-dep:DIR=/c d/wt\n",
            "a sibling named `wt 2` is not the checkout"
        );
        assert_eq!(
            rewrite_dep_info(
                "C:\\one\\x: C:\\one\\s.rs\n# env-dep:DIR=C:\\\\one\\\\crate\n",
                &[(r"C:\one", r"D:\two")],
                &["DIR"]
            ),
            "D:\\two\\x: D:\\two\\s.rs\n# env-dep:DIR=D:\\\\two\\\\crate\n"
        );
    }

    #[test]
    fn a_lane_nested_in_the_checkout_is_rewritten_once() {
        let lane = "/code/app/.gitpulse/scratch/x";
        let own = [
            ("/code/app/target", "/code/app/.gitpulse/scratch/x/target"),
            ("/code/app", lane),
        ];
        let text = "/code/app/target/debug/deps/a.d: /code/app/src/lib.rs\n\
                    # env-dep:OUT_DIR=/code/app/target/debug/build/a/1/out\n";
        assert_eq!(
            rewrite_dep_info(text, &own, &["OUT_DIR"]),
            text.replace("/code/app", lane)
        );
        let shared = [
            ("/code/app/target", "/code/app/target"),
            ("/code/app", lane),
        ];
        assert_eq!(
            replace_prefixes(
                "/code/app/target/debug/deps/a.rlib /code/app/src/lib.rs",
                &shared,
                Text::Value
            ),
            format!("/code/app/target/debug/deps/a.rlib {lane}/src/lib.rs")
        );
    }

    #[test]
    fn only_an_env_dep_that_names_an_output_folder_moves() {
        let text = "# env-dep:OUT_DIR=/w/a/out\n# env-dep:HINT=/w/a/x\n";
        assert_eq!(
            rewrite_dep_info(text, &[("/w/a", "/w/b")], &["OUT_DIR"]),
            "# env-dep:OUT_DIR=/w/b/out\n# env-dep:HINT=/w/a/x\n"
        );
    }

    #[test]
    fn a_neighbour_of_the_checkout_is_left_alone() {
        let moved = |input: &str, text| replace_prefixes(input, &[("/code/app", "/w/b")], text);
        for other in [
            "/code/app+fork/a",
            "/code/app@2/a",
            "/bk/code/app/a",
            "/code/app.bak",
            "/code/apps",
        ] {
            assert_eq!(moved(other, Text::Value), other);
        }
        assert_eq!(
            moved("in /code/app old/a", Text::Value),
            "in /code/app old/a"
        );
        assert_eq!(
            moved(
                "-L/code/app/x '/code/app' a=/code/app:/code/app",
                Text::Value
            ),
            "-L/w/b/x '/w/b' a=/w/b:/w/b"
        );
        assert_eq!(
            moved("\u{1b}[0m/code/app/src/lib.rs:3:5\n", Text::Value),
            "\u{1b}[0m/w/b/src/lib.rs:3:5\n"
        );
        assert_eq!(moved("/x/a\\ /code/app", Text::DepRule), "/x/a\\ /code/app");
    }

    #[test]
    fn the_profile_folder_is_above_a_units_output_folder() {
        let profile = Some(Path::new("/t/debug"));
        assert_eq!(profile_dir(Path::new("/t/debug/deps")), profile);
        assert_eq!(profile_dir(Path::new("/t/debug/build/a/1f/out")), profile);
        assert_eq!(profile_dir(Path::new("/t/debug/a/b/c/out")), None);
    }

    #[test]
    fn only_a_recorded_spelling_of_the_folder_counts() {
        let folders = [r"C:\wt", r"\\?\C:\wt"];
        assert!(spelled_under(r"C:\wt\src\a.rs", &folders));
        assert!(spelled_under(r"C:\wt/src/a.rs", &folders));
        assert!(!spelled_under(r"c:\wt\src\a.rs", &folders), "another case");
        assert!(!spelled_under(r"C:\wt 2\a.rs", &folders), "a sibling");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_on_the_way_to_a_file_in_the_checkout_is_seen() {
        use std::os::unix::fs::symlink;
        let root = folder("linked");
        let checkout = root.join("real/wt");
        put(&checkout.join("v1/data.txt"), "one");
        symlink(root.join("real"), root.join("spelled")).unwrap();
        symlink("v1", checkout.join("current")).unwrap();
        symlink(checkout.join("v1"), root.join("from-outside")).unwrap();
        symlink(root.join("real"), checkout.join("up")).unwrap();
        let passes = |written: PathBuf| passes_a_link(&written, &checkout);
        assert!(!passes(checkout.join("v1/data.txt")), "no link");
        assert!(
            !passes(root.join("spelled/wt/v1/data.txt")),
            "another spelling of the checkout"
        );
        assert!(passes(checkout.join("current/data.txt")), "in the checkout");
        assert!(
            passes(checkout.join("current/../v1/data.txt")),
            "before `..`"
        );
        assert!(
            passes(root.join("from-outside/data.txt")),
            "into the checkout"
        );
        assert!(
            passes(checkout.join("up/wt/v1/data.txt")),
            "a link in the checkout to one of its parents"
        );
        fs::remove_dir_all(root).unwrap();
    }

    fn split(list: &[&str]) -> Option<Vec<String>> {
        split_options(&list.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn every_spelling_of_a_codegen_option_reads_the_same() {
        for spelled in [
            &["-C", "extra_filename=-a_b"][..],
            &["-Cextra_filename=-a_b"],
            &["--codegen", "extra_filename=-a_b"],
            &["--codegen=extra-filename=-a_b"],
        ] {
            assert_eq!(split(spelled).unwrap(), ["-C", "extra-filename=-a_b"]);
        }
        assert_eq!(split(&["-C"]), None, "no value");
    }

    #[test]
    fn a_short_option_not_known_completely_is_left_to_rustc() {
        for cluster in [
            "-OCinstrument-coverage",
            "-gCincremental=/i",
            "-gZunstable-options",
            "-vg",
            "-Og",
            "-ofile",
            "-x",
        ] {
            assert_eq!(split(&["--edition", "2021", cluster]), None, "{cluster}");
        }
        let cargo = [
            "-vV",
            "-g",
            "-O",
            "-L",
            "-x",
            "-ldylib=z",
            "-Awarnings",
            "-D",
            "warnings",
            "-",
        ];
        assert_eq!(split(&cargo).unwrap(), cargo);
    }

    #[test]
    fn coverage_and_profile_compiles_are_never_cached() {
        for flag in [
            "-Cinstrument_coverage",
            "-Cprofile_use=/p",
            "-Cprofile-sample-use=/p",
            "-Cprofile_generate",
            "-Cincremental=/i",
        ] {
            let flags = split(&[flag]).unwrap();
            assert!(is_uncacheable_codegen_flag(&flags[1]), "{flag}");
        }
        assert!(!is_uncacheable_codegen_flag("debuginfo=2"));
    }

    #[test]
    fn a_proc_macro_with_its_own_linker_is_told_from_the_rest() {
        let own = |list: &[&str]| links_a_proc_macro_its_own_way(&split(list).unwrap());
        for flag in ["-Clinker=/l", "-Clink_arg=-Wl,-x", "-Clink-args=/o.o"] {
            assert!(own(&["--crate-type", "proc-macro", flag]), "{flag}");
            assert!(own(&["--crate-type=lib,proc-macro", flag]), "{flag}");
            assert!(!own(&["--crate-type", "lib", flag]), "{flag}");
        }
        assert!(!own(&["--crate-type", "proc-macro", "-Cprefer-dynamic"]));
    }

    #[test]
    fn a_relative_cache_folder_is_refused() {
        assert!(absolute_cache_dir("cache").is_err());
        assert!(absolute_cache_dir("./cache").is_err());
        let here = std::env::temp_dir();
        assert_eq!(absolute_cache_dir(here.to_str().unwrap()).unwrap(), here);
    }

    /// One `key = value` per line, standing in for the TOML reader.
    pub(crate) fn read(file: &Path) -> Option<CargoConfig> {
        let text = fs::read_to_string(file).ok()?;
        let mut config = CargoConfig::default();
        for line in text.lines() {
            match line.split_once('=') {
                Some(("rustc-wrapper", value)) => config.rustc_wrapper = Some(value.into()),
                Some(("include", value)) => config.include.push(value.into()),
                _ => {}
            }
        }
        Some(config)
    }

    pub(crate) fn put(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn the_persons_wrapper_is_found_the_way_cargo_finds_it() {
        let root = folder("wrapper");
        let write = |path: &str, text: &str| put(&root.join(path), text);
        fs::create_dir_all(root.join("repo/app/src")).unwrap();
        for name in ["sccache", "nearer", "old-name", "included", "mine"] {
            write(&format!("bin/{name}"), "");
        }
        let bin = root.join("bin");
        let home = root.join(".cargo");
        let pwd = root.join("repo/app/src");
        let find = |env: Option<&str>| {
            persons_wrapper(
                env.map(OsString::from),
                Some(&pwd),
                Some(&home),
                Some(bin.as_os_str()),
                &read,
            )
        };

        assert_eq!(find(None), None);
        write(".cargo/config.toml", "rustc-wrapper=sccache");
        assert_eq!(
            find(None),
            Some(bin.join("sccache")),
            "the home folder, last"
        );
        write("repo/.cargo/config.toml", "rustc-wrapper=tools/wrap");
        assert_eq!(find(None), Some(root.join("repo/tools/wrap")));
        write("repo/app/.cargo/config.toml", "rustc-wrapper=nearer");
        assert_eq!(find(None), Some(bin.join("nearer")), "a subfolder wins");
        write("repo/app/.cargo/config", "rustc-wrapper=old-name");
        assert_eq!(
            find(None),
            Some(bin.join("old-name")),
            "`config` before `config.toml`"
        );
        write("repo/app/.cargo/config", "include=extra.toml");
        write("repo/app/.cargo/extra.toml", "rustc-wrapper=included");
        assert_eq!(find(None), Some(bin.join("included")));
        write("repo/app/.cargo/config", "rustc-wrapper=");
        assert_eq!(find(None), None, "empty turns wrappers off");
        write(
            "repo/app/.cargo/config",
            "rustc-wrapper=/x/waylode-rustc-0.4.0",
        );
        assert_eq!(find(None), None, "never ourselves");

        assert_eq!(
            find(Some("mine")),
            Some(bin.join("mine")),
            "the variable wins"
        );
        assert_eq!(find(Some("./w")), Some(pwd.join("./w")));
        assert_eq!(find(Some("")), None);
        assert_eq!(find(Some("/opt/waylode-rustc")), None);
        assert_eq!(find(Some("not-installed")), None);
        fs::remove_dir_all(root).unwrap();
    }
}
