// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a view asks of the window that holds it.
//!
//! A view draws itself and runs its own work. It does not know the other
//! views, so going to one, saying something in a toast, or opening a page
//! outside the app is an event the window answers.

use std::path::PathBuf;

/// Somewhere in the app. Ids of views and sections are those of
/// `src/lib/views/viewRegistry.ts`, which saved sessions and links use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    /// A view and, when it has any, one of its sections.
    View {
        view: &'static str,
        section: Option<&'static str>,
    },
    /// Opens a repository, or brings its tab forward.
    Repository(PathBuf),
    Commit {
        repo: PathBuf,
        oid: String,
    },
    /// The changes of a commit, or of the working tree with `commit: None`.
    Diff {
        repo: PathBuf,
        commit: Option<String>,
        path: Option<String>,
        staged: bool,
    },
    File {
        repo: PathBuf,
        path: String,
        line: Option<usize>,
    },
    Blame {
        repo: PathBuf,
        path: String,
    },
    PullRequest {
        repo: PathBuf,
        number: u64,
    },
    Issue {
        repo: PathBuf,
        number: u64,
    },
    Task {
        id: String,
    },
    /// A conversation with an agent.
    Thread {
        id: String,
    },
    /// A terminal that is already running.
    Terminal {
        id: String,
    },
    /// A new terminal. `command` is typed for the person, never run unasked.
    NewTerminal {
        cwd: PathBuf,
        command: Option<String>,
    },
    /// Settings, at a section id of `src/lib/ui/settingsSections.ts`.
    Settings {
        section: Option<String>,
    },
    /// What may have caused a symbol to change, ready to ask about `symbol`.
    Suspects {
        repo: PathBuf,
        symbol: String,
    },
    /// Where a missing tool is installed or an index is built, by tool name.
    ToolSetup {
        tool: String,
    },
    Fleet,
    Agents,
    Diagnostics,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToastKind {
    Success,
    #[default]
    Info,
    Warning,
    Error,
}

/// A message over the window. An error stays until it is dismissed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToastRequest {
    pub kind: ToastKind,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SurfaceEvent {
    Go(Destination),
    Toast(ToastRequest),
    /// A web address for the person's browser.
    OpenUrl(String),
    /// A folder or file for the system's file manager.
    Reveal(PathBuf),
    /// Text for an agent. The window asks which one and puts the text in its
    /// box: nothing is sent unasked.
    HandToAgent {
        repo: PathBuf,
        text: String,
    },
    /// The view changed this repository; what shows it should read it again.
    RepositoryChanged(PathBuf),
}

impl SurfaceEvent {
    pub fn toast(kind: ToastKind, message: impl Into<String>) -> Self {
        Self::Toast(ToastRequest {
            kind,
            message: message.into(),
        })
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self::toast(ToastKind::Error, message)
    }

    pub fn success(message: impl Into<String>) -> Self {
        Self::toast(ToastKind::Success, message)
    }
}
