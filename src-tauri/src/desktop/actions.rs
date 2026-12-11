//! Menu / Finder action IDs shared between the native menu and the frontend.

pub const CLEAR_RECENTS: &str = "clear-recents";
pub const CHECK_UPDATES: &str = "check-updates";
pub const STAGE_ALL: &str = "stage-all";
pub const UNSTAGE_ALL: &str = "unstage-all";
pub const CREATE_BRANCH: &str = "create-branch";
pub const RENAME_BRANCH: &str = "rename-branch";
pub const OPERATION_CONTINUE: &str = "operation-continue";
pub const OPERATION_ABORT: &str = "operation-abort";
pub const OPERATION_SKIP: &str = "operation-skip";
pub const COPY_REPO_PATH: &str = "copy-repo-path";
pub const COPY_BRANCH: &str = "copy-branch";
pub const COPY_COMMIT: &str = "copy-commit";
pub const REVEAL_REPO: &str = "reveal-repo";
pub const OPEN_REMOTE: &str = "open-remote";
pub const ACTIVATE_REPO: &str = "activate-repo";
pub const REPOSITORY_PREFIX: &str = "activate-repo:";
pub const FOCUS_AGENT: &str = "focus-agent";
pub const FOCUS_AGENT_PREFIX: &str = "focus-agent:";
pub const FOCUS_WINDOW: &str = "focus-window";
pub const FOCUS_WINDOW_PREFIX: &str = "focus-window:";
pub const REDOCK_FOCUSED_WINDOW: &str = "redock-focused-window";
pub const DETACH_ACTIVE_PANE: &str = "detach-active-pane";

pub const OPEN: &str = "open";
pub const CLONE: &str = "clone";
pub const SETTINGS: &str = "settings";
pub const WALKTHROUGH: &str = "walkthrough";
pub const PERMISSIONS: &str = "permissions";
pub const SHORTCUTS: &str = "shortcuts";
pub const DIAGNOSTICS: &str = "diagnostics";
pub const DOCUMENTATION: &str = "documentation";
pub const RELEASE_NOTES: &str = "release-notes";
pub const REPORT_ISSUE: &str = "report-issue";
pub const SETUP_TOOLS: &str = "setup-tools";
pub const SAFE_MODE: &str = "safe-mode";
pub const ZOOM_IN: &str = "zoom-in";
pub const ZOOM_OUT: &str = "zoom-out";
pub const RESET_ZOOM: &str = "reset-zoom";
pub const REFRESH: &str = "refresh";
pub const TOGGLE_THEME: &str = "toggle-theme";
pub const THEME_SYSTEM: &str = "theme-system";
pub const THEME_LIGHT: &str = "theme-light";
pub const THEME_DARK: &str = "theme-dark";
pub const TAB_WORK: &str = "tab-work";
pub const TAB_HISTORY: &str = "tab-history";
pub const TAB_CODE: &str = "tab-code";
pub const TAB_INSIGHTS: &str = "tab-insights";
pub const TAB_MAVI: &str = "tab-mavi";
/// Fleet is workspace-scoped, not a repository view, so it is deliberately
/// NOT a `tab-*` id: those are parsed back into a `ViewTab` and stored on the
/// active repository's session, which is exactly what Fleet must not be.
pub const FLEET: &str = "fleet";
/// Agents is workspace-scoped, like Fleet. A `tab-*` id would be stored on
/// the active repository's session and destroyed on every tab switch.
pub const AGENTS: &str = "agents";
/// The terminal dock, for the same reason it is not a `tab-*` id: the terminal
/// is no longer a view. It renders beneath whichever view is on screen, so
/// parsing it into a `ViewTab` would store a destination that does not exist.
pub const TERMINAL_DOCK: &str = "terminal-dock";
pub const FETCH: &str = "fetch";
pub const PULL: &str = "pull";
pub const PUSH: &str = "push";
pub const STASH: &str = "stash";
pub const STASH_POP: &str = "stash-pop";
pub const QUICK_COMMIT: &str = "quick-commit";
pub const REBASE: &str = "rebase";
pub const PALETTE: &str = "palette";
pub const FOCUS_FILTER: &str = "focus-filter";
pub const OPEN_RECENT: &str = "open-recent";
pub const RECENT_PREFIX: &str = "open-recent:";
pub const RECENT_EMPTY: &str = "recent-empty";
pub const CLOSE_TAB: &str = "close-tab";
pub const NEXT_REPO_TAB: &str = "next-repo-tab";
pub const PREV_REPO_TAB: &str = "prev-repo-tab";
pub const REOPEN_REPO_TAB: &str = "reopen-repo-tab";
pub const REPO_TAB_1: &str = "repo-tab-1";
pub const REPO_TAB_2: &str = "repo-tab-2";
pub const REPO_TAB_3: &str = "repo-tab-3";
pub const REPO_TAB_4: &str = "repo-tab-4";
pub const REPO_TAB_5: &str = "repo-tab-5";
pub const REPO_TAB_6: &str = "repo-tab-6";
pub const REPO_TAB_7: &str = "repo-tab-7";
pub const REPO_TAB_8: &str = "repo-tab-8";
/// Digit 9 selects the LAST repository tab, as in a browser, however many are open.
pub const REPO_TAB_LAST: &str = "repo-tab-9";
/// Jump-to-repository-tab ids in digit order: `REPO_TAB_IDS[n - 1]` is digit `n`.
pub const REPO_TAB_IDS: [&str; 9] = [
    REPO_TAB_1,
    REPO_TAB_2,
    REPO_TAB_3,
    REPO_TAB_4,
    REPO_TAB_5,
    REPO_TAB_6,
    REPO_TAB_7,
    REPO_TAB_8,
    REPO_TAB_LAST,
];

/// Native projection of viewRegistry.ts, checked in both directions by
/// view-menu-contract.test.ts. Parsing and menu construction share this list.
pub struct SectionMenu {
    pub title: &'static str,
    pub entries: &'static [(&'static str, &'static str)],
}

pub const SECTION_MENUS: &[SectionMenu] = &[
    SectionMenu {
        title: "Work",
        entries: &[
            ("section:work:overview", "Overview"),
            ("section:work:remote", "Remote"),
            ("section:work:tasks", "Tasks"),
        ],
    },
    SectionMenu {
        title: "Code",
        entries: &[
            ("section:code:explorer", "Explorer"),
            ("section:code:map", "Map"),
        ],
    },
    SectionMenu {
        title: "History",
        entries: &[
            ("section:history:graph", "Graph"),
            ("section:history:diff", "Diff"),
        ],
    },
    SectionMenu {
        title: "Insights",
        entries: &[
            ("section:insights:pulse", "Pulse"),
            ("section:insights:coverage", "Coverage"),
            ("section:insights:health", "Health"),
            ("section:insights:storage", "Storage"),
        ],
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeAction {
    ActivateRepo(String),
    FocusAgent(String),
    FocusWindow(String),
    RedockFocusedWindow,
    DetachActivePane,
    ClearRecents,
    CheckUpdates,
    StageAll,
    UnstageAll,
    CreateBranch,
    RenameBranch,
    OperationContinue,
    OperationAbort,
    OperationSkip,
    CopyRepoPath,
    CopyBranch,
    CopyCommit,
    RevealRepo,
    OpenRemote,

    Open,
    Clone,
    Settings,
    Walkthrough,
    Permissions,
    Shortcuts,
    Diagnostics,
    Documentation,
    ReleaseNotes,
    ReportIssue,
    SetupTools,
    SafeMode,
    ZoomIn,
    ZoomOut,
    ResetZoom,
    Section(&'static str),
    Refresh,
    ToggleTheme,
    ThemeSystem,
    ThemeLight,
    ThemeDark,
    TabWork,
    TabHistory,
    TabCode,
    TabInsights,
    TabMavi,
    Fleet,
    Agents,
    TerminalDock,
    Fetch,
    Pull,
    Push,
    Stash,
    StashPop,
    QuickCommit,
    Rebase,
    Palette,
    FocusFilter,
    OpenRecent(String),
    CloseTab,
    NextRepoTab,
    PrevRepoTab,
    ReopenRepoTab,
    /// Jump to repository tab N (1–8) or the last one (9). Carries its id so
    /// `event_id` needs no index arithmetic, as `Section` does.
    RepoTab(&'static str),
}

impl NativeAction {
    pub fn parse(id: &str) -> Option<Self> {
        if let Some(path) = id.strip_prefix(REPOSITORY_PREFIX) {
            return (!path.is_empty()).then(|| Self::ActivateRepo(path.to_string()));
        }
        if let Some(agent_id) = id.strip_prefix(FOCUS_AGENT_PREFIX) {
            return (!agent_id.is_empty()).then(|| Self::FocusAgent(agent_id.to_string()));
        }
        if let Some(label) = id.strip_prefix(FOCUS_WINDOW_PREFIX) {
            return (!label.is_empty()).then(|| Self::FocusWindow(label.to_string()));
        }
        if id.starts_with("section:") {
            return SECTION_MENUS
                .iter()
                .flat_map(|group| group.entries)
                .find(|(known, _)| *known == id)
                .map(|(known, _)| Self::Section(known));
        }
        if let Some(path) = id.strip_prefix(RECENT_PREFIX) {
            if path.is_empty() {
                return None;
            }
            return Some(Self::OpenRecent(path.to_string()));
        }
        Some(match id {
            CLEAR_RECENTS => Self::ClearRecents,
            CHECK_UPDATES => Self::CheckUpdates,
            STAGE_ALL => Self::StageAll,
            UNSTAGE_ALL => Self::UnstageAll,
            CREATE_BRANCH => Self::CreateBranch,
            RENAME_BRANCH => Self::RenameBranch,
            OPERATION_CONTINUE => Self::OperationContinue,
            OPERATION_ABORT => Self::OperationAbort,
            OPERATION_SKIP => Self::OperationSkip,
            COPY_REPO_PATH => Self::CopyRepoPath,
            COPY_BRANCH => Self::CopyBranch,
            COPY_COMMIT => Self::CopyCommit,
            REVEAL_REPO => Self::RevealRepo,
            OPEN_REMOTE => Self::OpenRemote,

            OPEN => Self::Open,
            CLONE => Self::Clone,
            SETTINGS => Self::Settings,
            WALKTHROUGH => Self::Walkthrough,
            PERMISSIONS => Self::Permissions,
            SHORTCUTS => Self::Shortcuts,
            DIAGNOSTICS => Self::Diagnostics,
            DOCUMENTATION => Self::Documentation,
            RELEASE_NOTES => Self::ReleaseNotes,
            REPORT_ISSUE => Self::ReportIssue,
            SETUP_TOOLS => Self::SetupTools,
            SAFE_MODE => Self::SafeMode,
            ZOOM_IN => Self::ZoomIn,
            ZOOM_OUT => Self::ZoomOut,
            RESET_ZOOM => Self::ResetZoom,
            REFRESH => Self::Refresh,
            TOGGLE_THEME => Self::ToggleTheme,
            THEME_SYSTEM => Self::ThemeSystem,
            THEME_LIGHT => Self::ThemeLight,
            THEME_DARK => Self::ThemeDark,
            TAB_WORK => Self::TabWork,
            TAB_HISTORY => Self::TabHistory,
            TAB_CODE => Self::TabCode,
            TAB_INSIGHTS => Self::TabInsights,
            TAB_MAVI => Self::TabMavi,
            FLEET => Self::Fleet,
            AGENTS => Self::Agents,
            TERMINAL_DOCK => Self::TerminalDock,
            FETCH => Self::Fetch,
            PULL => Self::Pull,
            PUSH => Self::Push,
            STASH => Self::Stash,
            STASH_POP => Self::StashPop,
            QUICK_COMMIT => Self::QuickCommit,
            REBASE => Self::Rebase,
            PALETTE => Self::Palette,
            FOCUS_FILTER => Self::FocusFilter,
            CLOSE_TAB => Self::CloseTab,
            NEXT_REPO_TAB => Self::NextRepoTab,
            PREV_REPO_TAB => Self::PrevRepoTab,
            REOPEN_REPO_TAB => Self::ReopenRepoTab,
            REDOCK_FOCUSED_WINDOW => Self::RedockFocusedWindow,
            DETACH_ACTIVE_PANE => Self::DetachActivePane,
            REPO_TAB_1 => Self::RepoTab(REPO_TAB_1),
            REPO_TAB_2 => Self::RepoTab(REPO_TAB_2),
            REPO_TAB_3 => Self::RepoTab(REPO_TAB_3),
            REPO_TAB_4 => Self::RepoTab(REPO_TAB_4),
            REPO_TAB_5 => Self::RepoTab(REPO_TAB_5),
            REPO_TAB_6 => Self::RepoTab(REPO_TAB_6),
            REPO_TAB_7 => Self::RepoTab(REPO_TAB_7),
            REPO_TAB_8 => Self::RepoTab(REPO_TAB_8),
            REPO_TAB_LAST => Self::RepoTab(REPO_TAB_LAST),
            RECENT_EMPTY => return None,
            _ => return None,
        })
    }

    pub fn event_id(&self) -> &'static str {
        match self {
            Self::ActivateRepo(_) => ACTIVATE_REPO,
            Self::FocusAgent(_) => FOCUS_AGENT,
            Self::FocusWindow(_) => FOCUS_WINDOW,
            Self::RedockFocusedWindow => REDOCK_FOCUSED_WINDOW,
            Self::DetachActivePane => DETACH_ACTIVE_PANE,
            Self::ClearRecents => CLEAR_RECENTS,
            Self::CheckUpdates => CHECK_UPDATES,
            Self::StageAll => STAGE_ALL,
            Self::UnstageAll => UNSTAGE_ALL,
            Self::CreateBranch => CREATE_BRANCH,
            Self::RenameBranch => RENAME_BRANCH,
            Self::OperationContinue => OPERATION_CONTINUE,
            Self::OperationAbort => OPERATION_ABORT,
            Self::OperationSkip => OPERATION_SKIP,
            Self::CopyRepoPath => COPY_REPO_PATH,
            Self::CopyBranch => COPY_BRANCH,
            Self::CopyCommit => COPY_COMMIT,
            Self::RevealRepo => REVEAL_REPO,
            Self::OpenRemote => OPEN_REMOTE,

            Self::Open => OPEN,
            Self::Clone => CLONE,
            Self::Settings => SETTINGS,
            Self::Walkthrough => WALKTHROUGH,
            Self::Permissions => PERMISSIONS,
            Self::Shortcuts => SHORTCUTS,
            Self::Diagnostics => DIAGNOSTICS,
            Self::Documentation => DOCUMENTATION,
            Self::ReleaseNotes => RELEASE_NOTES,
            Self::ReportIssue => REPORT_ISSUE,
            Self::SetupTools => SETUP_TOOLS,
            Self::SafeMode => SAFE_MODE,
            Self::ZoomIn => ZOOM_IN,
            Self::ZoomOut => ZOOM_OUT,
            Self::ResetZoom => RESET_ZOOM,
            Self::Section(id) => id,
            Self::Refresh => REFRESH,
            Self::ToggleTheme => TOGGLE_THEME,
            Self::ThemeSystem => THEME_SYSTEM,
            Self::ThemeLight => THEME_LIGHT,
            Self::ThemeDark => THEME_DARK,
            Self::TabWork => TAB_WORK,
            Self::TabHistory => TAB_HISTORY,
            Self::TabCode => TAB_CODE,
            Self::TabInsights => TAB_INSIGHTS,
            Self::TabMavi => TAB_MAVI,
            Self::Fleet => FLEET,
            Self::Agents => AGENTS,
            Self::TerminalDock => TERMINAL_DOCK,
            Self::Fetch => FETCH,
            Self::Pull => PULL,
            Self::Push => PUSH,
            Self::Stash => STASH,
            Self::StashPop => STASH_POP,
            Self::QuickCommit => QUICK_COMMIT,
            Self::Rebase => REBASE,
            Self::Palette => PALETTE,
            Self::FocusFilter => FOCUS_FILTER,
            Self::OpenRecent(_) => OPEN_RECENT,
            Self::CloseTab => CLOSE_TAB,
            Self::NextRepoTab => NEXT_REPO_TAB,
            Self::PrevRepoTab => PREV_REPO_TAB,
            Self::ReopenRepoTab => REOPEN_REPO_TAB,
            Self::RepoTab(id) => id,
        }
    }

    pub fn path(&self) -> Option<&str> {
        match self {
            Self::OpenRecent(path)
            | Self::ActivateRepo(path)
            | Self::FocusAgent(path)
            | Self::FocusWindow(path) => Some(path),
            _ => None,
        }
    }

    pub fn recent_menu_id(path: &str) -> String {
        format!("{RECENT_PREFIX}{path}")
    }

    pub fn focus_agent_menu_id(id: &str) -> String {
        format!("{FOCUS_AGENT_PREFIX}{id}")
    }

    pub fn focus_window_menu_id(label: &str) -> String {
        format!("{FOCUS_WINDOW_PREFIX}{label}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn section_catalog_round_trips_and_rejects_unknown_destinations() {
        let entries: Vec<_> = SECTION_MENUS
            .iter()
            .flat_map(|group| group.entries)
            .collect();
        // 12 is owned by `scripts/view-menu-contract.test.ts`, which compares
        // this catalog against the frontend view registry entry by entry and
        // label by label. This assertion is the cheap smoke check beside it —
        // it went stale at 16 once when the section count dropped, again at 15
        // when History gained Suspects, and again at 16 when Insights gained
        // Secrets, at 17 when Code gained Search, at 18 before Secrets folded
        // into Health (17) and Code's Search and Blame became toggles inside
        // Explorer (15), at 15 when Reflog folded into History › Graph (14),
        // at 14 when Work's Resolve folded into Policy (13), at 13 when
        // Policy's cards moved to Overview, Remote and Settings (12), and at
        // 12 when History's Suspects folded into Graph as a list (11); the
        // parity contract is what proves the number is the right one rather
        // than just the current one.
        assert_eq!(entries.len(), 11);
        let unique: std::collections::HashSet<_> = entries.iter().map(|(id, _)| id).collect();
        assert_eq!(unique.len(), entries.len());
        for (id, _) in entries {
            let action = NativeAction::parse(id).expect("section is actionable");
            assert_eq!(action.event_id(), *id);
            assert_eq!(action.path(), None);
        }
        for id in [
            "section:",
            "section:work",
            "section:work:diff",
            "section:history:diff:extra",
            "section:__proto__:graph",
            // Retired: Search and Blame are toggles inside Code's Explorer.
            "section:code:search",
            "section:code:blame",
        ] {
            assert_eq!(NativeAction::parse(id), None);
        }
    }

    #[test]
    fn help_and_zoom_actions_round_trip() {
        for id in [
            WALKTHROUGH,
            PERMISSIONS,
            SHORTCUTS,
            DIAGNOSTICS,
            DOCUMENTATION,
            RELEASE_NOTES,
            REPORT_ISSUE,
            SETUP_TOOLS,
            ZOOM_IN,
            ZOOM_OUT,
            RESET_ZOOM,
        ] {
            let action = NativeAction::parse(id).expect("menu item is actionable");
            assert_eq!(action.event_id(), id);
            assert_eq!(action.path(), None);
        }
    }

    #[test]
    fn parse_known_commands() {
        assert_eq!(NativeAction::parse(OPEN), Some(NativeAction::Open));
        assert_eq!(NativeAction::parse(CLONE), Some(NativeAction::Clone));
        assert_eq!(NativeAction::parse(SETTINGS), Some(NativeAction::Settings));
        assert_eq!(NativeAction::parse(PALETTE), Some(NativeAction::Palette));
        assert_eq!(
            NativeAction::parse(QUICK_COMMIT),
            Some(NativeAction::QuickCommit)
        );
        assert_eq!(NativeAction::parse(CLOSE_TAB), Some(NativeAction::CloseTab));
        assert_eq!(
            NativeAction::parse(NEXT_REPO_TAB),
            Some(NativeAction::NextRepoTab)
        );
        assert_eq!(
            NativeAction::parse(PREV_REPO_TAB),
            Some(NativeAction::PrevRepoTab)
        );
        assert_eq!(
            NativeAction::parse(REOPEN_REPO_TAB),
            Some(NativeAction::ReopenRepoTab)
        );
        assert_eq!(NativeAction::parse(TAB_WORK), Some(NativeAction::TabWork));
        assert_eq!(NativeAction::parse(TAB_CODE), Some(NativeAction::TabCode));
        assert_eq!(
            NativeAction::parse(TAB_INSIGHTS),
            Some(NativeAction::TabInsights)
        );
        assert_eq!(NativeAction::parse(TAB_MAVI), Some(NativeAction::TabMavi));
        assert_eq!(
            NativeAction::parse(TERMINAL_DOCK),
            Some(NativeAction::TerminalDock)
        );
        // Retired views must not resolve, or an old menu build would silently
        // store a `ViewTab` this app has no pane for. The terminal became a
        // dock; Diff and Reflog became sections of History.
        assert_eq!(NativeAction::parse("tab-terminal"), None);
        assert_eq!(NativeAction::parse("tab-diff"), None);
        assert_eq!(NativeAction::parse("tab-reflog"), None);
        // Reflog then folded into History › Graph as its "HEAD moves" list,
        // so its section id must not resolve either: an old menu build
        // naming it would store a section this app has no pane for.
        assert_eq!(NativeAction::parse("section:history:reflog"), None);
        assert!(NativeAction::parse("section:history:graph").is_some());
        // Pulse, Coverage, Health and Storage became sections of Insights.
        assert_eq!(NativeAction::parse("tab-pulse"), None);
        assert_eq!(NativeAction::parse("tab-coverage"), None);
        assert_eq!(NativeAction::parse("tab-health"), None);
        assert_eq!(NativeAction::parse("tab-storage"), None);
        // GitHub, MANVI, Stack and Resolve became sections of Work.
        assert_eq!(NativeAction::parse("tab-github"), None);
        assert_eq!(NativeAction::parse("tab-manvi"), None);
        assert_eq!(NativeAction::parse("tab-stack"), None);
        assert_eq!(NativeAction::parse("tab-conflict"), None);
        // Resolve folded into Policy, then both into Overview, which leads
        // with the conflict editor while a merge or rebase is parked.
        assert_eq!(NativeAction::parse("section:work:resolve"), None);
        assert_eq!(NativeAction::parse("section:work:policy"), None);
        assert!(NativeAction::parse("section:work:overview").is_some());
        // Files and Blame became sections of Code.
        assert_eq!(NativeAction::parse("tab-files"), None);
        assert_eq!(NativeAction::parse("tab-blame"), None);
        assert_eq!(NativeAction::parse("nope"), None);
        assert_eq!(NativeAction::parse(RECENT_EMPTY), None);
        assert_eq!(NativeAction::parse(RECENT_PREFIX), None);
    }

    #[test]
    fn parse_recent_keeps_colons_in_path() {
        let id = NativeAction::recent_menu_id(r"C:\Users\acme\repo");
        assert_eq!(
            NativeAction::parse(&id),
            Some(NativeAction::OpenRecent(r"C:\Users\acme\repo".into()))
        );
        let unix = NativeAction::recent_menu_id("/Users/acme/my:repo");
        assert_eq!(
            NativeAction::parse(&unix),
            Some(NativeAction::OpenRecent("/Users/acme/my:repo".into()))
        );
    }

    #[test]
    fn event_payload_uses_stable_ids() {
        let recent = NativeAction::OpenRecent("/tmp/repo".into());
        assert_eq!(recent.event_id(), OPEN_RECENT);
        assert_eq!(recent.path(), Some("/tmp/repo"));
        assert_eq!(NativeAction::Fetch.event_id(), FETCH);
        assert_eq!(NativeAction::QuickCommit.event_id(), QUICK_COMMIT);
        assert_eq!(NativeAction::Fetch.path(), None);
        assert_eq!(NativeAction::Settings.event_id(), SETTINGS);
        assert_eq!(NativeAction::Settings.path(), None);
        assert_eq!(NativeAction::CloseTab.event_id(), CLOSE_TAB);
        assert_eq!(NativeAction::NextRepoTab.event_id(), NEXT_REPO_TAB);
        assert_eq!(NativeAction::PrevRepoTab.event_id(), PREV_REPO_TAB);
        assert_eq!(NativeAction::ReopenRepoTab.event_id(), REOPEN_REPO_TAB);
    }

    #[test]
    fn repo_tab_jumps_round_trip_in_digit_order() {
        assert_eq!(REPO_TAB_IDS.len(), 9);
        for (index, id) in REPO_TAB_IDS.iter().enumerate() {
            assert_eq!(*id, format!("repo-tab-{}", index + 1));
            let action = NativeAction::parse(id).expect("repository tab jump is actionable");
            assert_eq!(action, NativeAction::RepoTab(id));
            assert_eq!(action.event_id(), *id);
            assert_eq!(action.path(), None);
        }
        for id in ["repo-tab-0", "repo-tab-10", "repo-tab-", "repo-tab"] {
            assert_eq!(NativeAction::parse(id), None);
        }
    }

    #[test]
    fn focus_agent_round_trips_with_colons_and_rejects_empty() {
        let simple = NativeAction::focus_agent_menu_id("term-1");
        assert_eq!(simple, "focus-agent:term-1");
        let parsed = NativeAction::parse(&simple).expect("focus-agent id parses");
        assert_eq!(parsed, NativeAction::FocusAgent("term-1".into()));
        assert_eq!(parsed.event_id(), FOCUS_AGENT);
        assert_eq!(parsed.path(), Some("term-1"));

        let with_colon = NativeAction::focus_agent_menu_id("run:with:colon");
        let parsed_colon = NativeAction::parse(&with_colon).expect("colons survive");
        assert_eq!(parsed_colon.event_id(), FOCUS_AGENT);
        assert_eq!(parsed_colon.path(), Some("run:with:colon"));

        assert_eq!(NativeAction::parse(FOCUS_AGENT_PREFIX), None);
    }

    #[test]
    fn window_actions_round_trip_and_reject_empty_label() {
        let main_id = NativeAction::focus_window_menu_id("main");
        assert_eq!(main_id, "focus-window:main");
        let parsed = NativeAction::parse(&main_id).expect("focus-window parses");
        assert_eq!(parsed, NativeAction::FocusWindow("main".into()));
        assert_eq!(parsed.event_id(), FOCUS_WINDOW);
        assert_eq!(parsed.path(), Some("main"));

        assert_eq!(NativeAction::parse(FOCUS_WINDOW_PREFIX), None);
        assert_eq!(
            NativeAction::parse(REDOCK_FOCUSED_WINDOW),
            Some(NativeAction::RedockFocusedWindow)
        );
        assert_eq!(
            NativeAction::parse(DETACH_ACTIVE_PANE),
            Some(NativeAction::DetachActivePane)
        );
    }
}
