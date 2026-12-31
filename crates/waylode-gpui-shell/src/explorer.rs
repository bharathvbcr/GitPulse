// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Mounts the native file explorer: in a window, or headless to check it.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use gpui::{TestAppContext, VisualTestContext};
use waylode_gpui_views::explorer::document::Body;
use waylode_gpui_views::explorer::{bind_keys, ExplorerView, WaylodeExplorerBackend};

/// What was asked for on the command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExplorerArgs {
    Headless { repo: PathBuf },
    Window { repo: PathBuf, open: Vec<String> },
}

/// Reads `--headless-explorer [REPO]` and `--explorer REPO [--open PATH]...`;
/// `None` when neither is there.
pub fn parse_explorer_args(args: &[String]) -> Option<Result<ExplorerArgs, String>> {
    let headless = args.iter().any(|arg| arg == "--headless-explorer");
    if !headless && !args.iter().any(|arg| arg == "--explorer") {
        return None;
    }
    let mut repo = None;
    let mut open = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--headless-explorer" | "--explorer" => {}
            "--open" if !headless => match rest.next() {
                Some(path) => open.push(path.clone()),
                None => return Some(Err("--open expects a path in the repository".to_owned())),
            },
            other if other.starts_with('-') || repo.is_some() => {
                return Some(Err(format!("unexpected argument {other:?}")));
            }
            path => repo = Some(PathBuf::from(path)),
        }
    }
    Some(match (headless, repo) {
        (true, repo) => Ok(ExplorerArgs::Headless {
            repo: repo.unwrap_or_else(|| PathBuf::from(".")),
        }),
        (false, Some(repo)) => Ok(ExplorerArgs::Window { repo, open }),
        (false, None) => Err("--explorer expects a repository path".to_owned()),
    })
}

fn backend(repo: PathBuf) -> Result<Arc<WaylodeExplorerBackend>, String> {
    let repo = repo
        .canonicalize()
        .map_err(|err| format!("{}: {err}", repo.display()))?;
    let repo = repo
        .to_str()
        .ok_or("the repository path is not valid UTF-8")?;
    Ok(Arc::new(WaylodeExplorerBackend::new(repo)))
}

/// What a headless mount found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplorerSummary {
    pub files: usize,
    /// Changed files the tree marks.
    pub changed: u32,
    /// The text file that was opened, if the repository has one.
    pub opened: Option<String>,
    pub lines: usize,
    pub read_only: bool,
}

/// Mounts [`ExplorerView`] over a real repository without a display, opens its
/// first text file and that file's changes, and reports what it saw.
pub fn verify_headless_explorer(repo: &std::path::Path) -> Result<ExplorerSummary, String> {
    let backend = backend(repo.to_path_buf())?;
    let result = Arc::new(Mutex::new(None));
    let out = Arc::clone(&result);
    gpui::run_test_once(
        1,
        Box::new(move |dispatcher| {
            let mut cx = TestAppContext::build(dispatcher, None);
            cx.update(bind_keys);
            let (backend, cx) = (backend.clone(), &mut cx);
            let window = cx.add_window(|window, cx| ExplorerView::new(backend, window, cx));
            let mut cx = VisualTestContext::from_window(window.into(), cx);
            cx.run_until_parked();
            let outcome = window
                .root(&mut cx)
                .map_err(|err| format!("no root view: {err}"))
                .and_then(|view| check(&view, &mut cx));
            *out.lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
        }),
    );
    let outcome = result.lock().unwrap_or_else(PoisonError::into_inner).take();
    outcome.unwrap_or_else(|| Err("the mount did not produce a result".to_owned()))
}

/// Files tried before giving up on finding one with text.
const MAX_TRIES: usize = 20;

fn check(
    view: &gpui::Entity<ExplorerView>,
    cx: &mut VisualTestContext,
) -> Result<ExplorerSummary, String> {
    if let Some(message) = view.read_with(cx, |view, _| view.failure().map(str::to_owned)) {
        return Err(message);
    }
    view.update(cx, |view, cx| view.set_all_folded(false, cx));
    let (files, changed, paths) = view.read_with(cx, |view, _| {
        let tree = view.tree();
        let rows = tree.visible_rows();
        (
            tree.report().files,
            rows.iter()
                .filter(|r| r.depth == 0)
                .map(|r| r.changed)
                .sum(),
            rows.into_iter()
                .filter(|row| !row.expanded && tree.index_of(&row.path).is_some())
                .map(|row| row.path)
                .take(MAX_TRIES)
                .collect::<Vec<_>>(),
        )
    });
    let mut summary = ExplorerSummary {
        files,
        changed,
        opened: None,
        lines: 0,
        read_only: false,
    };
    for path in paths {
        view.update_in(cx, |view, window, cx| {
            view.open_file(&path, true, true, window, cx);
        });
        cx.run_until_parked();
        let found = view.read_with(cx, |view, cx| {
            let document = view.document(&path)?.read(cx);
            if let Body::Failed(message) = document.body() {
                return Some(Err(message.clone()));
            }
            Some(Ok((
                document.buffer()?.line_count(),
                document.read_only().is_some(),
            )))
        });
        if let Some(found) = found {
            (summary.lines, summary.read_only) = found.map_err(|err| format!("{path}: {err}"))?;
            view.update_in(cx, |view, window, cx| view.open_changes(&path, window, cx));
            cx.run_until_parked();
            summary.opened = Some(path);
            break;
        }
    }
    Ok(summary)
}

/// Opens the explorer in a window of its own and returns when it is closed.
#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(
        target_os = "linux",
        any(feature = "native-window", feature = "native-webview")
    )
))]
pub fn launch_explorer_window(repo: PathBuf, open: Vec<String>) -> Result<(), String> {
    use gpui::AppContext;
    use waylode_gpui_views::explorer::ExplorerBackend;

    let backend = backend(repo)?;
    let title = format!("{} \u{2013} Waylode", backend.name());
    run_window(&title, move |window, cx| {
        bind_keys(cx);
        cx.new(|cx| {
            let mut view = ExplorerView::new(backend, window, cx);
            for path in &open {
                view.open_file(path, true, true, window, cx);
            }
            view
        })
    })
}

/// Runs the application with one window and returns when that is closed.
#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    all(
        target_os = "linux",
        any(feature = "native-window", feature = "native-webview")
    )
))]
pub(crate) fn run_window<V: gpui::Render>(
    title: &str,
    build: impl FnOnce(&mut gpui::Window, &mut gpui::App) -> gpui::Entity<V> + 'static,
) -> Result<(), String> {
    use gpui::{px, size, Bounds, TitlebarOptions, WindowBounds, WindowOptions};

    let title = title.to_owned();
    let failure = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&failure);
    gpui_platform::application().run(move |cx: &mut gpui::App| {
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1280.), px(820.)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some(title.into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let opened = cx.open_window(options, build);
        cx.spawn(async move |cx| {
            let opened = opened.await;
            cx.update(|cx| match opened {
                Ok(_) => cx.activate(true),
                Err(err) => {
                    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(err.to_string());
                    cx.quit();
                }
            });
        })
        .detach();
    });
    let failure = failure
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    failure.map_or(Ok(()), Err)
}

/// The default Linux build links no display server.
#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    all(
        target_os = "linux",
        any(feature = "native-window", feature = "native-webview")
    )
)))]
pub fn launch_explorer_window(_repo: PathBuf, _open: Vec<String>) -> Result<(), String> {
    Err("this build has no window support; build with `--features native-window`".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Option<Result<ExplorerArgs, String>> {
        parse_explorer_args(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn the_two_modes_parse_and_mistakes_are_named() {
        assert_eq!(parse(&["--headless-bridge"]), None);
        assert_eq!(
            parse(&["--headless-explorer"]),
            Some(Ok(ExplorerArgs::Headless { repo: ".".into() }))
        );
        assert_eq!(
            parse(&["--explorer", "/r", "--open", "a", "--open", "b"]),
            Some(Ok(ExplorerArgs::Window {
                repo: "/r".into(),
                open: vec!["a".into(), "b".into()],
            }))
        );
        for bad in [
            &["--explorer"][..],
            &["--explorer", "/r", "/s"],
            &["--explorer", "/r", "--open"],
            &["--explorer", "/r", "--bogus"],
        ] {
            assert!(matches!(parse(bad), Some(Err(_))), "{bad:?}");
        }
    }

    #[test]
    fn a_missing_repository_is_an_error() {
        let missing = std::path::Path::new("/no/such/repository");
        assert!(verify_headless_explorer(missing).is_err());
    }
}
