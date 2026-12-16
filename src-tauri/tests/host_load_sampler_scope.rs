//! The host-load sampler runs only in the GitPulse app process.
//!
//! The ruling this pins: `gitpulsed`, the agent server and the hooks never
//! sample. Each would otherwise contend for the snapshot's writer election —
//! and a hook sampling per tool call would be the load it exists to measure.
//! So the one call that starts the app's sampler, `sysload::start_app`, must
//! sit in `lib.rs::run`'s setup, which only the app binary reaches, and no
//! other shipped binary may reach `run` or name the sampler at all.

mod common;

use std::path::{Path, PathBuf};

fn crate_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Lines of `source` before its first `#[cfg(test)]` module: production code.
fn production(source: &str) -> &str {
    source
        .find("#[cfg(test)]\nmod tests")
        .map_or(source, |end| &source[..end])
}

#[test]
fn only_the_app_starts_the_sampler() {
    let mut files = Vec::new();
    rust_files(&crate_dir().join("src"), &mut files);
    assert!(files.len() > 100, "walked only {} files", files.len());
    let sampler_module = crate_dir().join("src").join("sysload");
    let mut starts = Vec::new();
    for file in &files {
        if file.starts_with(&sampler_module) {
            continue;
        }
        let source = std::fs::read_to_string(file).unwrap();
        for (n, line) in production(&source).lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            if code.contains("sysload::start_app(") || code.contains("sysload::start(") {
                // Forward slashes on every platform: Windows would display
                // `src\lib.rs`, and the check below names `src/lib.rs`.
                let rel = file
                    .strip_prefix(crate_dir())
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                starts.push(format!("{rel}:{}", n + 1));
            }
        }
    }
    assert_eq!(starts.len(), 1, "the sampler is started from {starts:?}");
    assert!(starts[0].starts_with("src/lib.rs:"), "{starts:?}");

    // That one start is inside the function `run`'s setup calls.
    let lib = std::fs::read_to_string(crate_dir().join("src/lib.rs")).unwrap();
    let start_fn = lib
        .find("fn start_host_load_sampler")
        .expect("lib.rs names the function that starts the sampler");
    let start_call = lib.find("sysload::start_app(").unwrap();
    let run_fn = lib.find("pub fn run() {").expect("lib.rs has run()");
    assert!(
        start_fn < start_call && start_call < run_fn,
        "start_app moved out of start_host_load_sampler"
    );
    assert!(
        lib[run_fn..].contains("start_host_load_sampler(app.handle())"),
        "run()'s setup no longer starts the sampler"
    );
}

#[test]
fn no_shipped_binary_but_the_app_reaches_the_sampler() {
    for bin in common::shipped_binaries() {
        let source = std::fs::read_to_string(crate_dir().join(&bin)).unwrap();
        let reaches_run = source.contains("waylode_lib::run()");
        assert_eq!(
            reaches_run,
            bin == "src/main.rs",
            "{bin}: only the app binary may call waylode_lib::run(), which starts the sampler"
        );
        assert!(
            !source.contains("sysload::start_app") && !source.contains("sysload::start("),
            "{bin} starts the full app host-load sampler"
        );
        if bin == "src/bin/waylode-mcp.rs" {
            assert!(
                source.contains("sysload::start_headless_default()"),
                "{bin} must start the lightweight headless fallback sampler"
            );
        } else {
            assert!(
                !source.contains("sysload::start"),
                "{bin} starts a host-load sampler of its own"
            );
        }
    }
}

/// The pre-crash trace is appended by the elected sampler and nobody else. The
/// ring file's writer is named only by its own module (the sampler no longer
/// holds one: its trace thread does, behind the feed), and the feed that owns
/// that thread is named only by that module and the sampler, in production
/// code, so no hook, no CLI and no second code path in the app can write the
/// ring (and no reader process can: it never holds the election).
///
/// Rewritten when the append moved off the tick: it used to require the
/// sampler to name `TraceWriter`; the same rule is now pinned on `TraceFeed`.
#[test]
fn only_the_elected_sampler_appends_to_the_trace() {
    let mut files = Vec::new();
    rust_files(&crate_dir().join("src"), &mut files);
    let sysload = crate_dir().join("src").join("sysload");
    let mut writer_namers = Vec::new();
    let mut namers = Vec::new();
    for file in &files {
        let rel = file
            .strip_prefix(crate_dir())
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        // Test modules (`tests.rs`, `*_tests.rs`, `tests/`) exercise it.
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name == "tests.rs" || name.ends_with("_tests.rs") || rel.contains("/tests/") {
            continue;
        }
        let source = std::fs::read_to_string(file).unwrap();
        let names = |word: &str| {
            production(&source)
                .lines()
                .any(|line| line.split("//").next().unwrap_or("").contains(word))
        };
        if names("TraceWriter") {
            writer_namers.push(rel.clone());
        }
        if names("TraceFeed") {
            namers.push(rel);
        }
    }
    writer_namers.sort();
    namers.sort();
    assert_eq!(
        writer_namers,
        ["src/sysload/trace.rs"],
        "something besides the trace module names the ring writer"
    );
    assert_eq!(
        namers,
        ["src/sysload/sampler.rs", "src/sysload/trace.rs"],
        "something besides the sampler names the trace feed"
    );
    // Inside the sampler, the feed is started only behind the election, and
    // a record is offered only behind the election and the switch:
    // `trace::due` takes both.
    let sampler = std::fs::read_to_string(sysload.join("sampler.rs")).unwrap();
    let production = production(&sampler);
    assert!(
        production.contains("writer.is_some() && trace_feed.is_none()"),
        "the sampler no longer starts the trace feed only once it is the elected writer"
    );
    assert!(
        production.contains("trace::due(writer.is_some(), enabled,"),
        "the sampler no longer gates the append on being the elected writer"
    );
}
