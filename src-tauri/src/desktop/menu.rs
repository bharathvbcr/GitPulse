// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::actions::{self, NativeAction};
use tauri::menu::{
    AboutMetadata, CheckMenuItem, IsMenuItem, Menu, MenuItem, MenuItemKind, PredefinedMenuItem,
    Submenu, HELP_SUBMENU_ID, WINDOW_SUBMENU_ID,
};
use tauri::{AppHandle, Runtime};

/// File-menu accelerators for repository tabs. CmdOrCtrl+1–9 jump to a
/// repository tab (`REPO_TAB_BINDINGS`); the views take a different chord.
const CLOSE_REPO_TAB_ACCEL: &str = "CmdOrCtrl+Shift+W";
const REOPEN_REPO_TAB_ACCEL: &str = "CmdOrCtrl+Shift+Y";
const NEXT_REPO_TAB_ACCEL: &str = "Ctrl+Tab";
const PREV_REPO_TAB_ACCEL: &str = "Ctrl+Shift+Tab";

/// The Work view's accelerator (the other views take `VIEW_TAB_BINDINGS_*`).
const WORK_ACCEL: &str = "F10";

/// App-menu Settings accelerator. The comma is the platform-standard ⌘, binding.
const SETTINGS_ACCEL: &str = "CmdOrCtrl+,";

/// Fleet accelerator.
///
/// Deliberately NOT Shift+F10, which it used to be. Shift+F10 is the platform
/// key for "open the context menu", and `CommitRow` and `FileTreePanel` both
/// implement it as exactly that — a native menu accelerator is consumed before
/// the webview sees the keystroke, so binding Fleet to it took the only
/// keyboard route to those context menus away. ⌘⇧F is free and sits beside
/// ⌘F (Search Commits) rather than on top of a reserved chord.
const FLEET_ACCEL: &str = "CmdOrCtrl+Shift+F";

/// Agents accelerator. ⌘⇧A is free: the webview shortcut table does not
/// claim it, and it sits beside Fleet rather than on a reserved chord.
const AGENTS_ACCEL: &str = "CmdOrCtrl+Shift+A";

/// Push. Bound on macOS only: see [`macos_only_accel`]. The owner's assignment
/// (2026-12-07): ⌘⇧U pushes, and Next Urgent Agent is ⌘⇧J in the webview keymap.
const PUSH_ACCEL: &str = "CmdOrCtrl+Shift+U";

/// Open Repository, Search Commits and Refresh. Bound on macOS only: see
/// [`macos_only_accel`]. The webview answers the same chords elsewhere, unless
/// a terminal has focus (`offMacMenuChord` in `webviewShortcuts.ts`).
const OPEN_ACCEL: &str = "CmdOrCtrl+O";
const SEARCH_ACCEL: &str = "CmdOrCtrl+F";
const REFRESH_ACCEL: &str = "CmdOrCtrl+R";

/// A chord that is a native accelerator on macOS only.
///
/// Off macOS `CmdOrCtrl` is Control, and a native accelerator takes its key
/// before the webview does: Ctrl+Shift+U starts Unicode entry under IBus, and
/// Ctrl+R, Ctrl+F and Ctrl+O are the shell's in a terminal. There these items
/// carry no accelerator and stay reachable from the menu, the palette and the
/// webview keymap.
fn macos_only_accel(accel: &'static str, macos: bool) -> Option<&'static str> {
    macos.then_some(accel)
}

/// File-menu digit shortcuts: ⌘1–⌘8 select repository tab 1–8 and ⌘9 the last
/// one, as a browser does. The same on every OS, and a native accelerator so it
/// works while focus is in the terminal or an editor. The views must not reuse
/// these digits on the same modifier.
const REPO_TAB_BINDINGS: &[(&str, &str, &str)] = &[
    (actions::REPO_TAB_1, "Repository Tab 1", "CmdOrCtrl+1"),
    (actions::REPO_TAB_2, "Repository Tab 2", "CmdOrCtrl+2"),
    (actions::REPO_TAB_3, "Repository Tab 3", "CmdOrCtrl+3"),
    (actions::REPO_TAB_4, "Repository Tab 4", "CmdOrCtrl+4"),
    (actions::REPO_TAB_5, "Repository Tab 5", "CmdOrCtrl+5"),
    (actions::REPO_TAB_6, "Repository Tab 6", "CmdOrCtrl+6"),
    (actions::REPO_TAB_7, "Repository Tab 7", "CmdOrCtrl+7"),
    (actions::REPO_TAB_8, "Repository Tab 8", "CmdOrCtrl+8"),
    (actions::REPO_TAB_LAST, "Last Repository Tab", "CmdOrCtrl+9"),
];
const _: () = assert!(REPO_TAB_BINDINGS.len() == 9);

/// View-menu digit shortcuts on macOS: ⌥⌘1–4. Never ⌘⇧3, ⌘⇧4 or ⌘⇧5, which
/// are the system screenshot shortcuts, and never plain ⌥1–3, which are the
/// section chords the webview owns.
const VIEW_TAB_BINDINGS_MACOS: &[(&str, &str, &str)] = &[
    (actions::TAB_CODE, "Code", "CmdOrCtrl+Alt+1"),
    (actions::TAB_HISTORY, "History", "CmdOrCtrl+Alt+2"),
    (actions::TAB_INSIGHTS, "Insights", "CmdOrCtrl+Alt+3"),
    (actions::TAB_MAVI, "Manvi", "CmdOrCtrl+Alt+4"),
];

/// View-menu digit shortcuts on Windows and Linux: Ctrl+Shift+1–4. Not
/// Ctrl+Alt+digit, which is AltGr on many keyboard layouts and so types a
/// character instead of reaching the menu; not Alt+digit, which the webview
/// owns for sections. Ctrl+Shift is also the off-macOS convention the
/// terminal's own find and text-size chords use.
const VIEW_TAB_BINDINGS_OTHER: &[(&str, &str, &str)] = &[
    (actions::TAB_CODE, "Code", "Ctrl+Shift+1"),
    (actions::TAB_HISTORY, "History", "Ctrl+Shift+2"),
    (actions::TAB_INSIGHTS, "Insights", "Ctrl+Shift+3"),
    (actions::TAB_MAVI, "Manvi", "Ctrl+Shift+4"),
];

/// Nine digits are available; consolidation frees them as views merge, and
/// the list must never claim more than exist. Both tables name the same views
/// in the same order: only the chord differs per host.
const _: () = assert!(VIEW_TAB_BINDINGS_MACOS.len() <= 9);
const _: () = assert!(VIEW_TAB_BINDINGS_MACOS.len() == VIEW_TAB_BINDINGS_OTHER.len());

/// The view chords this host binds. Both tables are always compiled (the
/// choice is a value, not a `#[cfg]`), so the tests can check every host's
/// table from any host.
fn view_tab_bindings() -> &'static [(&'static str, &'static str, &'static str)] {
    if cfg!(target_os = "macos") {
        VIEW_TAB_BINDINGS_MACOS
    } else {
        VIEW_TAB_BINDINGS_OTHER
    }
}

/// Sentinel sent by the frontend when a catalogued native menu item is
/// explicitly unbound by the user. `MenuState::validate` rejects empty strings,
/// so `"unbind"` (matching `UNBIND_VALUE` in `keymapStore.ts`) clears the
/// accelerator in place without restarting.
const UNBOUND_ACCEL: &str = "unbind";

/// Always-bound default accelerators for catalogued native menu items outside
/// the view-tab and repository-tab tables.
const CATALOG_STATIC_DEFAULTS: &[(&str, &str)] = &[
    (actions::CLONE, "CmdOrCtrl+Shift+O"),
    (actions::CLOSE_TAB, CLOSE_REPO_TAB_ACCEL),
    (actions::REOPEN_REPO_TAB, REOPEN_REPO_TAB_ACCEL),
    (actions::NEXT_REPO_TAB, NEXT_REPO_TAB_ACCEL),
    (actions::PREV_REPO_TAB, PREV_REPO_TAB_ACCEL),
    (actions::SETTINGS, SETTINGS_ACCEL),
    (actions::FLEET, FLEET_ACCEL),
    (actions::AGENTS, AGENTS_ACCEL),
    (actions::TERMINAL_DOCK, "Ctrl+`"),
    (actions::TOGGLE_THEME, "CmdOrCtrl+Shift+T"),
    (actions::ZOOM_IN, "CmdOrCtrl+="),
    (actions::ZOOM_OUT, "CmdOrCtrl+-"),
    (actions::RESET_ZOOM, "CmdOrCtrl+0"),
    (actions::FETCH, "CmdOrCtrl+Shift+K"),
    (actions::PULL, "CmdOrCtrl+Shift+P"),
    (actions::SHORTCUTS, "CmdOrCtrl+/"),
];

/// macOS-only default accelerators (unbound natively off macOS to avoid
/// colliding with shell keys or Linux IBus Unicode entry).
const CATALOG_MACOS_ONLY_DEFAULTS: &[(&str, &str)] = &[
    (actions::OPEN, OPEN_ACCEL),
    (actions::FOCUS_FILTER, SEARCH_ACCEL),
    (actions::REFRESH, REFRESH_ACCEL),
    (actions::PUSH, PUSH_ACCEL),
];

/// Catalogued native menu items that ship with no default native accelerator,
/// but can receive a user override and must clear back to `None` on reset.
const CATALOG_NO_DEFAULT_ITEMS: &[&str] = &[
    actions::PALETTE,
    actions::STASH,
    actions::STASH_POP,
    actions::QUICK_COMMIT,
    actions::CREATE_BRANCH,
    actions::UNDO_OP,
    actions::REDO_OP,
];

/// Canonical host-resolved chord string (`mod+mod+KEY`), or `None` if malformed.
fn normalize_accelerator_chord(accel: &str, macos: bool) -> Option<String> {
    let trimmed = accel.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.contains('+') {
        return Some(trimmed.to_ascii_uppercase());
    }
    let (modifiers, key) = trimmed.rsplit_once('+')?;
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    let mut mods: Vec<&str> = Vec::new();
    for token in modifiers.split('+') {
        let m = match token.trim().to_ascii_lowercase().as_str() {
            "cmdorctrl" | "cmdorcontrol" | "commandorcontrol" | "commandorctrl" => {
                if macos {
                    "cmd"
                } else {
                    "ctrl"
                }
            }
            "cmd" | "command" | "super" | "meta" => "cmd",
            "ctrl" | "control" => "ctrl",
            "alt" | "option" => "alt",
            "shift" => "shift",
            _ => return None,
        };
        if !mods.contains(&m) {
            mods.push(m);
        }
    }
    mods.sort_unstable();
    Some(format!("{}+{}", mods.join("+"), key.to_ascii_uppercase()))
}

/// Platform safety guard for user-supplied native accelerator overrides:
/// refuses `Ctrl+Shift+U` off macOS (Linux IBus Unicode entry) and
/// `Cmd+Shift+3/4/5` on macOS (system screenshot chords).
fn is_safe_native_override(accel: &str, macos: bool) -> bool {
    let Some(chord) = normalize_accelerator_chord(accel, macos) else {
        return false;
    };
    if !macos && chord == "ctrl+shift+U" {
        return false;
    }
    if macos
        && matches!(
            chord.as_str(),
            "cmd+shift+3" | "cmd+shift+4" | "cmd+shift+5"
        )
    {
        return false;
    }
    true
}

/// Whether `id` is a catalogued native menu item whose accelerator is managed
/// by `apply_presentation` (so resets and unbinds clear stale chords in place).
fn is_catalogued_native_item(id: &str) -> bool {
    id == actions::TAB_WORK
        || VIEW_TAB_BINDINGS_MACOS.iter().any(|(tab, _, _)| *tab == id)
        || REPO_TAB_BINDINGS.iter().any(|(tab, _, _)| *tab == id)
        || CATALOG_STATIC_DEFAULTS
            .iter()
            .any(|(item_id, _)| *item_id == id)
        || CATALOG_MACOS_ONLY_DEFAULTS
            .iter()
            .any(|(item_id, _)| *item_id == id)
        || CATALOG_NO_DEFAULT_ITEMS.contains(&id)
}

/// The accelerator a menu item is built with on `macos` vs non-macOS hosts.
fn default_accelerator_for_host(id: &str, macos: bool) -> Option<&'static str> {
    if id == actions::TAB_WORK {
        let work_accel = WORK_ACCEL;
        return Some(work_accel);
    }
    let view_bindings = if macos {
        VIEW_TAB_BINDINGS_MACOS
    } else {
        VIEW_TAB_BINDINGS_OTHER
    };
    if let Some((_, _, accel)) = view_bindings.iter().find(|(tab, _, _)| *tab == id) {
        return Some(*accel);
    }
    if let Some((_, _, accel)) = REPO_TAB_BINDINGS.iter().find(|(tab, _, _)| *tab == id) {
        return Some(*accel);
    }
    if let Some((_, accel)) = CATALOG_STATIC_DEFAULTS
        .iter()
        .find(|(item_id, _)| *item_id == id)
    {
        return Some(*accel);
    }
    if let Some((_, accel)) = CATALOG_MACOS_ONLY_DEFAULTS
        .iter()
        .find(|(item_id, _)| *item_id == id)
    {
        return macos.then_some(*accel);
    }
    None
}

/// The accelerator a menu item is built with for the current host; `None` for
/// items that carry no default accelerator.
fn default_accelerator(id: &str) -> Option<&'static str> {
    if id == actions::TAB_WORK {
        return Some(WORK_ACCEL);
    }
    default_accelerator_for_host(id, cfg!(target_os = "macos"))
}

/// The accelerator to put on an item now for `macos` vs non-macOS hosts:
/// `None` if explicitly unbound (`"unbind"`), the person's safe override when
/// one applies, otherwise its host default so removing or rejecting an override
/// takes the old chord off without requiring a restart.
fn accelerator_to_apply_for_host<'a>(
    id: &str,
    overrides: &'a std::collections::BTreeMap<String, String>,
    macos: bool,
) -> Option<&'a str> {
    if let Some(override_accel) = overrides.get(id) {
        if override_accel == UNBOUND_ACCEL {
            return None;
        }
        if is_safe_native_override(override_accel, macos) {
            return Some(override_accel.as_str());
        }
    }
    default_accelerator_for_host(id, macos)
}

/// The accelerator to put on an item now on the current host.
fn accelerator_to_apply<'a>(
    id: &str,
    overrides: &'a std::collections::BTreeMap<String, String>,
) -> Option<&'a str> {
    accelerator_to_apply_for_host(id, overrides, cfg!(target_os = "macos"))
}

fn item<R: Runtime>(
    app: &AppHandle<R>,
    id: &str,
    title: &str,
    accelerator: Option<&str>,
) -> tauri::Result<MenuItemKind<R>> {
    if super::state::checkable(id) {
        Ok(MenuItemKind::Check(CheckMenuItem::with_id(
            app,
            id,
            title,
            true,
            false,
            accelerator,
        )?))
    } else {
        Ok(MenuItemKind::MenuItem(MenuItem::with_id(
            app,
            id,
            title,
            true,
            accelerator,
        )?))
    }
}

/// The switcher's last row when more repositories are open than it lists.
fn hidden_repositories_label(hidden: u32) -> String {
    if hidden == 1 {
        "1 More Open Repository in the Tab Bar".to_string()
    } else {
        format!("{hidden} More Open Repositories in the Tab Bar")
    }
}

fn recent_label(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .map(|n| n.to_string())
        .unwrap_or_else(|| path.to_string())
}

pub fn build_native_menu<R: Runtime>(
    app: &AppHandle<R>,
    recents: &[String],
    state: &super::state::MenuState,
) -> tauri::Result<Menu<R>> {
    let pkg = app.package_info();
    let about = AboutMetadata {
        name: Some("Waylode".into()),
        version: Some(pkg.version.to_string()),
        copyright: app.config().bundle.copyright.clone(),
        authors: app.config().bundle.publisher.clone().map(|p| vec![p]),
        ..Default::default()
    };

    let mut recent_items: Vec<MenuItem<R>> = Vec::new();
    if recents.is_empty() {
        recent_items.push(MenuItem::with_id(
            app,
            actions::RECENT_EMPTY,
            "No Recent Repositories",
            false,
            None::<&str>,
        )?);
    } else {
        for path in recents {
            recent_items.push(MenuItem::with_id(
                app,
                NativeAction::recent_menu_id(path),
                super::state::menu_text(&if recents
                    .iter()
                    .filter(|other| recent_label(other) == recent_label(path))
                    .count()
                    > 1
                {
                    path.clone()
                } else {
                    recent_label(path)
                }),
                true,
                None::<&str>,
            )?);
        }
    }
    let recent_refs: Vec<&dyn tauri::menu::IsMenuItem<R>> = recent_items
        .iter()
        .map(|item| item as &dyn tauri::menu::IsMenuItem<R>)
        .collect();
    let open_recent =
        Submenu::with_id_and_items(app, "open-recent-menu", "Open Recent", true, &recent_refs)?;

    open_recent.append(&PredefinedMenuItem::separator(app)?)?;
    open_recent.append(&item(
        app,
        actions::CLEAR_RECENTS,
        "Clear Recent Repositories",
        None,
    )?)?;

    let open_repositories = Submenu::with_id_and_items(
        app,
        "open-repositories-menu",
        "Open Repositories",
        true,
        &[],
    )?;
    if state.repositories.is_empty() {
        open_repositories.append(&MenuItem::with_id(
            app,
            "repositories:empty",
            "No Open Repositories",
            false,
            None::<&str>,
        )?)?;
    }
    for repo in &state.repositories {
        open_repositories.append(&CheckMenuItem::with_id(
            app,
            format!("{}{}", actions::REPOSITORY_PREFIX, repo.path),
            super::state::menu_text(&repo.label),
            true,
            repo.active,
            None::<&str>,
        )?)?;
    }
    if state.repositories_hidden > 0 {
        open_repositories.append(&MenuItem::with_id(
            app,
            "repositories:hidden",
            hidden_repositories_label(state.repositories_hidden),
            false,
            None::<&str>,
        )?)?;
    }

    let open_accel = macos_only_accel(OPEN_ACCEL, cfg!(target_os = "macos"));
    let open_item = item(app, actions::OPEN, "Open Repository…", open_accel)?;
    let clone_item = item(
        app,
        actions::CLONE,
        "Clone Repository…",
        Some("CmdOrCtrl+Shift+O"),
    )?;
    let close_tab_item = item(
        app,
        actions::CLOSE_TAB,
        "Close Repository Tab",
        Some(CLOSE_REPO_TAB_ACCEL),
    )?;
    let reopen_tab_item = item(
        app,
        actions::REOPEN_REPO_TAB,
        "Reopen Closed Repository",
        Some(REOPEN_REPO_TAB_ACCEL),
    )?;
    let next_tab_item = item(
        app,
        actions::NEXT_REPO_TAB,
        "Next Repository Tab",
        Some(NEXT_REPO_TAB_ACCEL),
    )?;
    let prev_tab_item = item(
        app,
        actions::PREV_REPO_TAB,
        "Previous Repository Tab",
        Some(PREV_REPO_TAB_ACCEL),
    )?;
    // Built from REPO_TAB_BINDINGS for the same reason as the view items: the
    // table is the one place the digits are listed.
    let repo_tab_items: Vec<MenuItemKind<R>> = REPO_TAB_BINDINGS
        .iter()
        .map(|(id, title, accel)| item(app, id, title, Some(accel)))
        .collect::<tauri::Result<_>>()?;
    let repo_tab_refs: Vec<&dyn IsMenuItem<R>> = repo_tab_items
        .iter()
        .map(|entry| entry as &dyn IsMenuItem<R>)
        .collect();
    let go_to_tab_menu = Submenu::with_items(app, "Go to Repository Tab", true, &repo_tab_refs)?;
    let close_window_item = PredefinedMenuItem::close_window(app, Some("Close Window"))?;
    let file_sep_tabs = PredefinedMenuItem::separator(app)?;
    let file_sep_close = PredefinedMenuItem::separator(app)?;
    #[cfg(not(target_os = "macos"))]
    let file_settings_sep = PredefinedMenuItem::separator(app)?;
    // macOS hosts Settings… in the app menu; Windows/Linux follow the
    // convention of a preferences entry at the bottom of the File menu.
    #[cfg(not(target_os = "macos"))]
    let file_settings_item = item(app, actions::SETTINGS, "Settings…", Some(SETTINGS_ACCEL))?;

    #[cfg_attr(target_os = "macos", allow(unused_mut))]
    let mut file_refs: Vec<&dyn tauri::menu::IsMenuItem<R>> = vec![
        &open_item,
        &clone_item,
        &open_recent,
        &open_repositories,
        &file_sep_tabs,
        &close_tab_item,
        &reopen_tab_item,
        &next_tab_item,
        &prev_tab_item,
        &go_to_tab_menu,
        &file_sep_close,
        &close_window_item,
    ];
    #[cfg(not(target_os = "macos"))]
    {
        file_refs.push(&file_settings_sep);
        file_refs.push(&file_settings_item);
    }
    let file_menu = Submenu::with_items(app, "File", true, &file_refs)?;

    let edit_menu = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &PredefinedMenuItem::undo(app, None)?,
            &PredefinedMenuItem::redo(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::cut(app, None)?,
            &PredefinedMenuItem::copy(app, None)?,
            &PredefinedMenuItem::paste(app, None)?,
            &PredefinedMenuItem::select_all(app, None)?,
        ],
    )?;

    // Built from the view table rather than nine hand-unrolled indexes.
    // The unrolled form silently required the list to be exactly nine long:
    // shortening it by one panics at startup, and lengthening it drops the
    // extra view from the menu with nothing to say so.
    let view_tab_items: Vec<MenuItemKind<R>> = view_tab_bindings()
        .iter()
        .map(|(id, title, accel)| item(app, id, title, Some(accel)))
        .collect::<tauri::Result<_>>()?;

    let work_item = item(
        app,
        actions::TAB_WORK,
        "Work",
        default_accelerator(actions::TAB_WORK),
    )?;
    let sep_one = PredefinedMenuItem::separator(app)?;
    let fleet_item = item(app, actions::FLEET, "Fleet", Some(FLEET_ACCEL))?;
    let agents_item = item(app, actions::AGENTS, "Agents", Some(AGENTS_ACCEL))?;
    let terminal_item = item(app, actions::TERMINAL_DOCK, "Dock", Some("Ctrl+`"))?;
    let sep_two = PredefinedMenuItem::separator(app)?;
    let search_accel = macos_only_accel(SEARCH_ACCEL, cfg!(target_os = "macos"));
    let search_item = item(app, actions::FOCUS_FILTER, "Search Commits…", search_accel)?;
    let palette_item = item(app, actions::PALETTE, "Command Palette…", None)?;
    let refresh_accel = macos_only_accel(REFRESH_ACCEL, cfg!(target_os = "macos"));
    let refresh_item = item(app, actions::REFRESH, "Refresh", refresh_accel)?;
    let sep_three = PredefinedMenuItem::separator(app)?;
    let theme_system = item(app, actions::THEME_SYSTEM, "Use System Appearance", None)?;
    let theme_light = item(app, actions::THEME_LIGHT, "Light Appearance", None)?;
    let theme_dark = item(app, actions::THEME_DARK, "Dark Appearance", None)?;
    let theme_toggle = item(
        app,
        actions::TOGGLE_THEME,
        "Toggle Dark / Light",
        Some("CmdOrCtrl+Shift+T"),
    )?;
    let sep_four = PredefinedMenuItem::separator(app)?;
    let fullscreen = PredefinedMenuItem::fullscreen(app, None)?;
    let zoom_in = item(app, actions::ZOOM_IN, "Zoom In", Some("CmdOrCtrl+="))?;
    let zoom_out = item(app, actions::ZOOM_OUT, "Zoom Out", Some("CmdOrCtrl+-"))?;
    let reset_zoom = item(app, actions::RESET_ZOOM, "Actual Size", Some("CmdOrCtrl+0"))?;
    let zoom_separator = PredefinedMenuItem::separator(app)?;

    let mut view_items: Vec<&dyn IsMenuItem<R>> = Vec::new();
    for entry in &view_tab_items {
        view_items.push(entry);
    }
    // Work is the projection of everything else — tasks, worktrees, pull
    // requests, runs and verdicts on one screen. It takes F10 rather than a
    // digit: the digits are spoken for, and renumbering them to make room
    // would break muscle memory for the sake of ordering.
    view_items.push(&work_item);
    view_items.push(&sep_one);
    // Neither Fleet nor the terminal is a repository view. Fleet shows every
    // open repository at once; the terminal is a dock beneath whichever view
    // is on screen. Both sit after the separator, away from the views.
    // Ctrl, not Cmd, on every platform — Cmd+` is the macOS window cycler.
    view_items.push(&fleet_item);
    view_items.push(&agents_item);
    view_items.push(&terminal_item);
    view_items.push(&sep_two);
    view_items.push(&search_item);
    view_items.push(&palette_item);
    view_items.push(&refresh_item);
    view_items.push(&sep_three);
    view_items.push(&theme_system);
    view_items.push(&theme_light);
    view_items.push(&theme_dark);
    view_items.push(&theme_toggle);
    view_items.push(&sep_four);
    view_items.push(&zoom_in);
    view_items.push(&zoom_out);
    view_items.push(&reset_zoom);
    view_items.push(&zoom_separator);
    view_items.push(&fullscreen);

    let view_menu = Submenu::with_items(app, "View", true, &view_items)?;

    // Sections are destinations within the four views, not new top-level
    // views. Keep the existing view accelerators and per-repository selection.
    let section_menus: Vec<Submenu<R>> = actions::SECTION_MENUS
        .iter()
        .map(|group| {
            let entries: Vec<MenuItemKind<R>> = group
                .entries
                .iter()
                .map(|(id, title)| item(app, id, title, None))
                .collect::<tauri::Result<_>>()?;
            let refs: Vec<&dyn IsMenuItem<R>> = entries
                .iter()
                .map(|entry| entry as &dyn IsMenuItem<R>)
                .collect();
            Submenu::with_items(app, group.title, true, &refs)
        })
        .collect::<tauri::Result<_>>()?;
    let section_refs: Vec<&dyn IsMenuItem<R>> = section_menus
        .iter()
        .map(|entry| entry as &dyn IsMenuItem<R>)
        .collect();
    let go_menu = Submenu::with_items(app, "Go", true, &section_refs)?;

    let push_accel = macos_only_accel(PUSH_ACCEL, cfg!(target_os = "macos"));
    let repo_menu = Submenu::with_items(
        app,
        "Repository",
        true,
        &[
            &item(app, actions::FETCH, "Fetch", Some("CmdOrCtrl+Shift+K"))?,
            &item(app, actions::PULL, "Pull", Some("CmdOrCtrl+Shift+P"))?,
            &item(app, actions::PUSH, "Push", push_accel)?,
            &PredefinedMenuItem::separator(app)?,
            &item(app, actions::STASH, "Stash Working Tree", None)?,
            &item(app, actions::STASH_POP, "Pop Stash", None)?,
            &PredefinedMenuItem::separator(app)?,
            &item(app, actions::STAGE_ALL, "Stage All", None)?,
            &item(app, actions::UNSTAGE_ALL, "Unstage All", None)?,
            &item(app, actions::QUICK_COMMIT, "Quick Commit…", None)?,
            &item(app, actions::REBASE, "Interactive Rebase…", None)?,
            &item(app, actions::CREATE_BRANCH, "Create Branch…", None)?,
            &item(app, actions::RENAME_BRANCH, "Rename Current Branch…", None)?,
            &PredefinedMenuItem::separator(app)?,
            &item(app, actions::UNDO_OP, "Undo Last Git Operation", None)?,
            &item(app, actions::REDO_OP, "Redo Git Operation", None)?,
            &PredefinedMenuItem::separator(app)?,
            &item(app, actions::OPERATION_CONTINUE, "Continue Operation", None)?,
            &item(app, actions::OPERATION_ABORT, "Abort Operation…", None)?,
            &item(app, actions::OPERATION_SKIP, "Skip Operation…", None)?,
            &PredefinedMenuItem::separator(app)?,
            &item(app, actions::COPY_REPO_PATH, "Copy Repository Path", None)?,
            &item(app, actions::COPY_BRANCH, "Copy Branch Name", None)?,
            &item(app, actions::COPY_COMMIT, "Copy HEAD SHA", None)?,
            &item(
                app,
                actions::REVEAL_REPO,
                // Each host's own name for its file manager. "File Manager" is
                // not what a Windows reader calls File Explorer, and the menu is
                // the one place GitPulse speaks the OS's vocabulary natively.
                if cfg!(target_os = "macos") {
                    "Reveal Repository in Finder"
                } else if cfg!(target_os = "windows") {
                    "Reveal Repository in File Explorer"
                } else {
                    "Reveal Repository in File Manager"
                },
                None,
            )?,
            &item(app, actions::OPEN_REMOTE, "Open Remote Website", None)?,
        ],
    )?;

    let window_menu = Submenu::with_id_and_items(
        app,
        WINDOW_SUBMENU_ID,
        "Window",
        true,
        &[
            &PredefinedMenuItem::minimize(app, None)?,
            &PredefinedMenuItem::maximize(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::close_window(app, None)?,
        ],
    )?;

    let help_menu = Submenu::with_id_and_items(
        app,
        HELP_SUBMENU_ID,
        "Help",
        true,
        &[
            #[cfg(not(target_os = "macos"))]
            &PredefinedMenuItem::about(app, None, Some(about.clone()))?,
            &item(app, actions::DOCUMENTATION, "Waylode Help", None)?,
            &item(app, actions::WALKTHROUGH, "Guided Walkthrough…", None)?,
            &item(
                app,
                actions::SHORTCUTS,
                "Keyboard Shortcuts…",
                Some("CmdOrCtrl+/"),
            )?,
            &PredefinedMenuItem::separator(app)?,
            &item(app, actions::DIAGNOSTICS, "Diagnostics…", None)?,
            &item(app, actions::PERMISSIONS, "Privacy & Permissions…", None)?,
            &item(app, actions::SETUP_TOOLS, "Set Up Optional Tools…", None)?,
            &item(
                app,
                actions::SAFE_MODE,
                "Enable Safe Mode (Disable Mods)",
                None,
            )?,
            &PredefinedMenuItem::separator(app)?,
            #[cfg(not(target_os = "macos"))]
            &item(app, actions::CHECK_UPDATES, "Check for Updates…", None)?,
            &item(app, actions::RELEASE_NOTES, "Release Notes", None)?,
            &item(app, actions::REPORT_ISSUE, "Report an Issue…", None)?,
        ],
    )?;

    #[cfg(target_os = "macos")]
    let app_menu = Submenu::with_items(
        app,
        "Waylode",
        true,
        &[
            &PredefinedMenuItem::about(app, None, Some(about))?,
            &PredefinedMenuItem::separator(app)?,
            &item(app, actions::SETTINGS, "Settings…", Some(SETTINGS_ACCEL))?,
            &item(app, actions::CHECK_UPDATES, "Check for Updates…", None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::services(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::hide(app, None)?,
            &PredefinedMenuItem::hide_others(app, None)?,
            &PredefinedMenuItem::show_all(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::quit(app, None)?,
        ],
    )?;

    #[cfg(target_os = "macos")]
    let menu = Menu::with_items(
        app,
        &[
            &app_menu,
            &file_menu,
            &edit_menu,
            &view_menu,
            &go_menu,
            &repo_menu,
            &window_menu,
            &help_menu,
        ],
    )?;

    #[cfg(not(target_os = "macos"))]
    let menu = Menu::with_items(
        app,
        &[
            &file_menu,
            &edit_menu,
            &view_menu,
            &go_menu,
            &repo_menu,
            &window_menu,
            &help_menu,
        ],
    )?;

    apply_presentation(&menu, state)?;
    Ok(menu)
}

/// Updates in place so a status refresh does not replace an open native menu.
pub fn apply_presentation<R: Runtime>(
    menu: &Menu<R>,
    state: &super::state::MenuState,
) -> tauri::Result<()> {
    fn visit<R: Runtime>(
        items: Vec<MenuItemKind<R>>,
        state: &super::state::MenuState,
    ) -> tauri::Result<()> {
        for entry in items {
            let id = entry.id().as_ref();
            let dynamic = id.starts_with(actions::RECENT_PREFIX)
                || id.starts_with(actions::REPOSITORY_PREFIX);
            let label = state.labels.iter().find(|label| label.id == id);
            match &entry {
                MenuItemKind::Submenu(sub) => visit(sub.items()?, state)?,
                MenuItemKind::MenuItem(item) if !dynamic && NativeAction::parse(id).is_some() => {
                    item.set_enabled(state.enabled(id))?;
                    if is_catalogued_native_item(id) || state.accelerators.contains_key(id) {
                        let _ = item.set_accelerator(accelerator_to_apply(id, &state.accelerators));
                    }
                    if let Some(label) = label {
                        item.set_text(super::state::menu_text(&label.text))?;
                    }
                }
                MenuItemKind::Check(item) if id.starts_with(actions::REPOSITORY_PREFIX) => {
                    let path = id
                        .strip_prefix(actions::REPOSITORY_PREFIX)
                        .unwrap_or_default();
                    item.set_checked(
                        state
                            .repositories
                            .iter()
                            .any(|repo| repo.path == path && repo.active),
                    )?;
                }
                MenuItemKind::Check(item) if !dynamic => {
                    item.set_enabled(state.enabled(id))?;
                    if is_catalogued_native_item(id) || state.accelerators.contains_key(id) {
                        let _ = item.set_accelerator(accelerator_to_apply(id, &state.accelerators));
                    }
                    item.set_checked(state.checked.iter().any(|checked| checked == id))?;
                    if let Some(label) = label {
                        item.set_text(super::state::menu_text(&label.text))?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
    visit(menu.items()?, state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removing_an_override_puts_the_default_accelerator_back() {
        use std::collections::BTreeMap;
        let mut overrides = BTreeMap::new();
        for (id, _, default) in view_tab_bindings() {
            assert_eq!(accelerator_to_apply(id, &overrides), Some(*default), "{id}");
        }
        assert_eq!(
            accelerator_to_apply(actions::TAB_WORK, &overrides),
            Some("F10")
        );

        overrides.insert(actions::TAB_CODE.to_string(), "Ctrl+Alt+J".to_string());
        assert_eq!(
            accelerator_to_apply(actions::TAB_CODE, &overrides),
            Some("Ctrl+Alt+J")
        );
        // The override is gone from the next presentation: the default returns.
        overrides.clear();
        assert_eq!(
            accelerator_to_apply(actions::TAB_CODE, &overrides),
            default_accelerator(actions::TAB_CODE)
        );
        assert!(default_accelerator(actions::TAB_CODE).is_some());
        // File, View, and Repository menu items also restore their defaults.
        assert_eq!(
            accelerator_to_apply(actions::FETCH, &overrides),
            Some("CmdOrCtrl+Shift+K")
        );
        assert_eq!(
            accelerator_to_apply(actions::CLOSE_TAB, &overrides),
            Some(CLOSE_REPO_TAB_ACCEL)
        );
        assert_eq!(
            accelerator_to_apply(actions::CLONE, &overrides),
            Some("CmdOrCtrl+Shift+O")
        );
        assert_eq!(
            accelerator_to_apply(actions::TOGGLE_THEME, &overrides),
            Some("CmdOrCtrl+Shift+T")
        );
        for (id, _, default) in REPO_TAB_BINDINGS {
            assert_eq!(accelerator_to_apply(id, &overrides), Some(*default), "{id}");
        }
        // Items with no default clear back to None when reset.
        overrides.insert(actions::STASH.to_string(), "CmdOrCtrl+Alt+X".to_string());
        assert_eq!(
            accelerator_to_apply(actions::STASH, &overrides),
            Some("CmdOrCtrl+Alt+X")
        );
        overrides.clear();
        assert_eq!(accelerator_to_apply(actions::STASH, &overrides), None);
        // Explicitly unbound items clear to None instead of keeping the default.
        overrides.insert(actions::CLOSE_TAB.to_string(), UNBOUND_ACCEL.to_string());
        assert_eq!(accelerator_to_apply(actions::CLOSE_TAB, &overrides), None);
        // Non-catalogued items remain None.
        assert_eq!(
            accelerator_to_apply(actions::DOCUMENTATION, &overrides),
            None
        );
    }

    #[test]
    fn platform_safety_refuses_linux_ibus_and_macos_screenshot_overrides() {
        use std::collections::BTreeMap;
        let mut overrides = BTreeMap::new();
        overrides.insert(actions::PUSH.to_string(), "Ctrl+Shift+U".to_string());
        // Linux/Windows refuses Ctrl+Shift+U (IBus Unicode entry) and falls back to None.
        assert_eq!(
            accelerator_to_apply_for_host(actions::PUSH, &overrides, false),
            None
        );
        // macOS allows CmdOrCtrl+Shift+U for Push.
        overrides.insert(actions::PUSH.to_string(), "CmdOrCtrl+Shift+U".to_string());
        assert_eq!(
            accelerator_to_apply_for_host(actions::PUSH, &overrides, true),
            Some("CmdOrCtrl+Shift+U")
        );
        // macOS refuses Cmd+Shift+3/4/5 screenshot chords and falls back to default.
        for digit in 3..=5 {
            overrides.insert(
                actions::CLOSE_TAB.to_string(),
                format!("Super+Shift+{digit}"),
            );
            assert_eq!(
                accelerator_to_apply_for_host(actions::CLOSE_TAB, &overrides, true),
                Some(CLOSE_REPO_TAB_ACCEL),
                "macOS must refuse Super+Shift+{digit}"
            );
        }
        // macOS-only defaults appear on macOS and are None off macOS.
        let empty = BTreeMap::new();
        for (id, accel) in [
            (actions::OPEN, OPEN_ACCEL),
            (actions::FOCUS_FILTER, SEARCH_ACCEL),
            (actions::REFRESH, REFRESH_ACCEL),
            (actions::PUSH, PUSH_ACCEL),
        ] {
            assert_eq!(default_accelerator_for_host(id, true), Some(accel), "{id}");
            assert_eq!(default_accelerator_for_host(id, false), None, "{id}");
            assert!(is_catalogued_native_item(id), "{id}");
            assert_eq!(accelerator_to_apply_for_host(id, &empty, true), Some(accel));
            assert_eq!(accelerator_to_apply_for_host(id, &empty, false), None);
        }
    }

    #[test]
    fn every_catalogued_native_item_is_a_known_action_with_consistent_defaults() {
        for (id, _) in CATALOG_STATIC_DEFAULTS
            .iter()
            .chain(CATALOG_MACOS_ONLY_DEFAULTS)
        {
            assert!(
                NativeAction::parse(id).is_some(),
                "{id} is not a known NativeAction"
            );
            assert!(is_catalogued_native_item(id), "{id} must be catalogued");
            assert!(
                default_accelerator_for_host(id, true).is_some(),
                "{id} must have a macOS default accelerator"
            );
        }
        for id in CATALOG_NO_DEFAULT_ITEMS {
            assert!(
                NativeAction::parse(id).is_some(),
                "{id} is not a known NativeAction"
            );
            assert!(is_catalogued_native_item(id), "{id} must be catalogued");
            assert_eq!(default_accelerator_for_host(id, true), None);
            assert_eq!(default_accelerator_for_host(id, false), None);
        }
    }

    #[test]
    fn hidden_repositories_label_counts_what_the_switcher_left_out() {
        assert_eq!(
            hidden_repositories_label(1),
            "1 More Open Repository in the Tab Bar"
        );
        assert_eq!(
            hidden_repositories_label(936),
            "936 More Open Repositories in the Tab Bar"
        );
    }

    #[test]
    fn recent_label_uses_final_path_component() {
        assert_eq!(recent_label("/Users/acme/gitpulse"), "gitpulse");
        assert_eq!(recent_label("/"), "/");
        assert_eq!(recent_label("gitpulse"), "gitpulse");
    }

    /// Hosts whose chords differ. Windows and Linux share one table.
    const HOSTS: [bool; 2] = [true, false];

    fn is_plain_digit_accelerator(accel: &str) -> bool {
        (1..=9).any(|digit| {
            accel == format!("CmdOrCtrl+{digit}")
                || accel == format!("Cmd+{digit}")
                || accel == format!("Ctrl+{digit}")
        })
    }

    /// An accelerator as the host resolves it: modifiers sorted, `CmdOrCtrl`
    /// expanded to Command on macOS and Control elsewhere, so `CmdOrCtrl+W`
    /// and `Ctrl+W` are one chord off macOS and two on it.
    fn resolved(accel: &str, macos: bool) -> String {
        let (modifiers, key) = accel.rsplit_once('+').expect("accelerator has a key");
        let mut mods: Vec<&str> = modifiers
            .split('+')
            .map(|token| match token.to_ascii_lowercase().as_str() {
                "cmdorctrl" | "cmdorcontrol" | "commandorcontrol" | "commandorctrl" => {
                    if macos {
                        "cmd"
                    } else {
                        "ctrl"
                    }
                }
                "cmd" | "command" | "super" | "meta" => "cmd",
                "ctrl" | "control" => "ctrl",
                "alt" | "option" => "alt",
                "shift" => "shift",
                other => panic!("unknown modifier {other:?} in {accel}"),
            })
            .collect();
        mods.sort_unstable();
        format!("{}+{}", mods.join("+"), key.to_ascii_uppercase())
    }

    fn view_table(macos: bool) -> &'static [(&'static str, &'static str, &'static str)] {
        if macos {
            VIEW_TAB_BINDINGS_MACOS
        } else {
            VIEW_TAB_BINDINGS_OTHER
        }
    }

    /// Every accelerator the tables and constants here bind on `macos` or off
    /// it, resolved. Inline literals elsewhere in the builder are covered by
    /// `scripts/view-menu-contract.test.ts`, which reads the whole file.
    fn bound_accelerators(macos: bool) -> Vec<(String, String)> {
        let mut all: Vec<(String, String)> = [
            ("close tab", CLOSE_REPO_TAB_ACCEL),
            ("reopen tab", REOPEN_REPO_TAB_ACCEL),
            ("next tab", NEXT_REPO_TAB_ACCEL),
            ("previous tab", PREV_REPO_TAB_ACCEL),
            ("settings", SETTINGS_ACCEL),
            ("fleet", FLEET_ACCEL),
            ("agents", AGENTS_ACCEL),
        ]
        .into_iter()
        .map(|(owner, accel)| (owner.to_string(), resolved(accel, macos)))
        .collect();
        all.extend(
            [
                ("push", PUSH_ACCEL),
                ("open", OPEN_ACCEL),
                ("search", SEARCH_ACCEL),
                ("refresh", REFRESH_ACCEL),
            ]
            .into_iter()
            .filter_map(|(owner, accel)| {
                macos_only_accel(accel, macos)
                    .map(|accel| (owner.to_string(), resolved(accel, macos)))
            }),
        );
        all.extend(
            REPO_TAB_BINDINGS
                .iter()
                .map(|(id, _, accel)| ((*id).to_string(), resolved(accel, macos))),
        );
        all.extend(
            view_table(macos)
                .iter()
                .map(|(id, _, accel)| ((*id).to_string(), resolved(accel, macos))),
        );
        all
    }

    /// Shift+F10 is the platform "open the context menu" key, and two
    /// components implement it for keyboard users. A native accelerator wins
    /// over the webview, so binding anything here to it silently disables
    /// them.
    #[test]
    fn no_accelerator_claims_the_context_menu_key() {
        assert_ne!(FLEET_ACCEL, "Shift+F10");
        for accel in [
            CLOSE_REPO_TAB_ACCEL,
            REOPEN_REPO_TAB_ACCEL,
            NEXT_REPO_TAB_ACCEL,
            PREV_REPO_TAB_ACCEL,
            SETTINGS_ACCEL,
            FLEET_ACCEL,
            AGENTS_ACCEL,
            PUSH_ACCEL,
        ] {
            assert!(
                !accel.eq_ignore_ascii_case("Shift+F10"),
                "{accel} takes the context-menu key"
            );
        }
        for (_, _, accel) in REPO_TAB_BINDINGS
            .iter()
            .chain(VIEW_TAB_BINDINGS_MACOS)
            .chain(VIEW_TAB_BINDINGS_OTHER)
        {
            assert!(
                !accel.eq_ignore_ascii_case("Shift+F10"),
                "{accel} takes the context-menu key"
            );
        }
    }

    #[test]
    fn no_two_bound_accelerators_collide_on_any_host() {
        for macos in HOSTS {
            let all = bound_accelerators(macos);
            // A parser that resolved nothing would pass the check below while
            // examining nothing.
            assert!(
                all.len() >= 7 + 9 + 3,
                "only {} accelerators resolved",
                all.len()
            );
            let mut seen = std::collections::HashMap::new();
            for (owner, chord) in &all {
                if let Some(first) = seen.insert(chord.clone(), owner.clone()) {
                    panic!(
                        "{chord} is bound by both {first} and {owner} (macos: {macos}); \
                         one of them silently never fires"
                    );
                }
            }
        }
    }

    #[test]
    fn push_has_its_chord_on_macos_and_none_elsewhere() {
        let push = |macos| {
            bound_accelerators(macos)
                .into_iter()
                .find(|(owner, _)| owner == "push")
                .map(|(_, chord)| chord)
        };
        assert_eq!(push(true).as_deref(), Some("cmd+shift+U"));
        assert_eq!(push(false), None);
    }

    /// Ctrl+R searches a shell's history, Ctrl+F moves its cursor and Ctrl+O
    /// runs a line. A native accelerator takes the key before a terminal can.
    #[test]
    fn no_accelerator_takes_the_shells_open_find_or_refresh_chord_off_macos() {
        for key in ["O", "F", "R"] {
            let bound = |macos: bool, chord: String| {
                bound_accelerators(macos)
                    .iter()
                    .any(|(_, taken)| *taken == chord)
            };
            assert!(bound(true, format!("cmd+{key}")), "⌘{key} is the menu's");
            assert!(!bound(false, format!("ctrl+{key}")), "Ctrl+{key} is taken");
        }
    }

    #[test]
    fn repository_tab_chords_and_view_chords_are_disjoint_on_every_host() {
        for macos in HOSTS {
            let repo: std::collections::HashSet<String> = REPO_TAB_BINDINGS
                .iter()
                .map(|(_, _, accel)| resolved(accel, macos))
                .collect();
            assert_eq!(repo.len(), 9);
            for (id, _, accel) in view_table(macos) {
                let chord = resolved(accel, macos);
                assert!(
                    !repo.contains(&chord),
                    "{id} ({accel}) shares a chord with a repository tab (macos: {macos})"
                );
            }
        }
    }

    #[test]
    fn view_chords_avoid_altgr_and_the_macos_screenshot_shortcuts() {
        for (_, _, accel) in VIEW_TAB_BINDINGS_OTHER {
            let chord = resolved(accel, false);
            // Ctrl+Alt is AltGr on many layouts: the keystroke types a
            // character and never reaches the menu.
            assert!(
                !(chord.contains("ctrl") && chord.contains("alt")),
                "{accel} is AltGr on some layouts"
            );
            // Plain Alt+digit is the webview's section chord.
            assert!(
                chord.contains("ctrl") && chord.contains("shift"),
                "{accel} must be Ctrl+Shift+digit off macOS"
            );
        }
        for (_, _, accel) in VIEW_TAB_BINDINGS_MACOS {
            let chord = resolved(accel, true);
            assert_eq!(chord.split('+').count(), 3, "{accel} is not Cmd+Alt+digit");
            assert!(
                chord.starts_with("alt+cmd+"),
                "{accel} must be Option+Command+digit"
            );
            for screenshot in ["cmd+shift+3", "cmd+shift+4", "cmd+shift+5"] {
                assert_ne!(chord.to_ascii_lowercase(), screenshot);
            }
        }
        // And no macOS accelerator at all may be ⌘⇧3/4/5.
        for (owner, chord) in bound_accelerators(true) {
            for digit in 3..=5 {
                assert_ne!(
                    chord,
                    format!("cmd+shift+{digit}"),
                    "{owner} takes a macOS screenshot shortcut"
                );
            }
        }
    }

    #[test]
    fn repo_tab_accelerators_take_the_digits_and_nothing_else_does() {
        assert_eq!(CLOSE_REPO_TAB_ACCEL, "CmdOrCtrl+Shift+W");
        assert_eq!(REOPEN_REPO_TAB_ACCEL, "CmdOrCtrl+Shift+Y");
        assert_eq!(NEXT_REPO_TAB_ACCEL, "Ctrl+Tab");
        assert_eq!(PREV_REPO_TAB_ACCEL, "Ctrl+Shift+Tab");

        // The other File-menu tab accelerators stay off the digits.
        for accel in [
            CLOSE_REPO_TAB_ACCEL,
            REOPEN_REPO_TAB_ACCEL,
            NEXT_REPO_TAB_ACCEL,
            PREV_REPO_TAB_ACCEL,
        ] {
            assert!(
                !is_plain_digit_accelerator(accel),
                "{accel} must not bind Cmd/Ctrl+1–9; those select repository tabs"
            );
        }
        // Repository tabs are CmdOrCtrl+1…9 in order, 9 being the last tab.
        let digits: Vec<String> = REPO_TAB_BINDINGS
            .iter()
            .map(|(_, _, accel)| (*accel).to_string())
            .collect();
        let expected: Vec<String> = (1..=9).map(|digit| format!("CmdOrCtrl+{digit}")).collect();
        assert_eq!(digits, expected);
        let ids: Vec<&str> = REPO_TAB_BINDINGS.iter().map(|(id, _, _)| *id).collect();
        assert_eq!(ids, actions::REPO_TAB_IDS);
        for (id, _, _) in REPO_TAB_BINDINGS {
            assert!(NativeAction::parse(id).is_some(), "{id} has no action");
        }
    }

    #[test]
    fn view_tabs_take_the_digits_from_one_without_a_gap() {
        // Asserted as a shape rather than a fixed list of nine: consolidation
        // retires views, and a hardcoded expectation would have to be rewritten
        // every time while checking nothing that matters. What matters is that
        // the digits start at 1, have no gap, and no two views share one — a
        // gap or a duplicate is a shortcut that silently does the wrong thing.
        for macos in HOSTS {
            let table = view_table(macos);
            let digits: Vec<String> = table
                .iter()
                .map(|(_, _, accel)| accel.rsplit('+').next().unwrap_or_default().to_string())
                .collect();
            let expected: Vec<String> = (1..=table.len()).map(|digit| digit.to_string()).collect();
            assert_eq!(digits, expected, "macos: {macos}");
            assert_eq!(table[0].0, actions::TAB_CODE);
            assert_eq!(table[1].0, actions::TAB_HISTORY);
            // Retired views must not linger in the binding list: a menu item
            // for a view the frontend cannot resolve is inert, and looks like a
            // bug in the app rather than a stale table here.
            for (id, _, _) in table {
                assert!(
                    NativeAction::parse(id).is_some(),
                    "{id} has a digit shortcut but no action"
                );
            }
        }
        // Both hosts bind the same views in the same order; only the chord moves.
        fn ids(table: &'static [(&'static str, &'static str, &'static str)]) -> Vec<&'static str> {
            table.iter().map(|(id, _, _)| *id).collect()
        }
        assert_eq!(ids(VIEW_TAB_BINDINGS_MACOS), ids(VIEW_TAB_BINDINGS_OTHER));
    }

    #[test]
    fn settings_menu_item_is_parseable_and_platform_standard() {
        assert_eq!(
            NativeAction::parse(actions::SETTINGS),
            Some(NativeAction::Settings)
        );
        // ⌘, is the macOS-standard application-settings accelerator; the
        // portable CmdOrCtrl spelling maps onto it per platform (⌘, on macOS,
        // Ctrl+, for the Windows/Linux File-menu entry).
        assert_eq!(
            SETTINGS_ACCEL, "CmdOrCtrl+,",
            "Settings accelerator must stay ⌘,"
        );
        assert!(!is_plain_digit_accelerator(SETTINGS_ACCEL));
        // tauri 2.x exposes no public Accelerator parse API (the type lives in
        // the internal muda crate); guard the accelerator shape here instead
        // and rely on the menu builder to reject malformed strings at runtime.
        let parts: Vec<&str> = SETTINGS_ACCEL.split('+').collect();
        assert_eq!(parts.len(), 2, "expected exactly one modifier and one key");
        assert!(parts.iter().all(|p| !p.is_empty()));
        // Every platform exposes exactly one Settings entry: app menu on macOS,
        // bottom of File elsewhere. build_native_menu enforces this by adding
        // file_settings_item only under #[cfg(not(target_os = "macos"))].
    }
}
