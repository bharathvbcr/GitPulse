//! Daemon-owned workspace, window, and binary pane tree state for `waylode-ptyd`.
//!
//! Keeps exact split topologies inside the daemon so reconnecting local or
//! remote clients reconstruct every workspace, window, and pane split across
//! app restarts and SSH disconnects.

use super::proto::{
    LayoutSnapshot, PaneClosed, PaneNode, PaneSplit, SplitDirection, WindowCreated, WindowLayout,
    WorkspaceLayout, PROTOCOL,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

/// Lookup metadata attached to a [`crate::terminal::TerminalListing`] when the
/// session is bound to a daemon-owned pane tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLayoutBinding {
    pub workspace_id: String,
    pub window_id: String,
    pub pane_id: String,
    pub layout_tree_id: String,
}

#[derive(Default)]
struct LayoutState {
    workspaces: HashMap<String, WorkspaceLayout>,
    /// Deterministic insertion order for `GetLayoutSnapshot`.
    workspace_order: Vec<String>,
}

/// Thread-safe daemon-owned layout tree store.
pub struct LayoutTreeStore {
    state: Mutex<LayoutState>,
    next_id: AtomicU64,
}

impl Default for LayoutTreeStore {
    fn default() -> Self {
        Self::new()
    }
}

impl LayoutTreeStore {
    pub fn new() -> Self {
        Self {
            state: Mutex::default(),
            next_id: AtomicU64::new(1),
        }
    }

    fn alloc_id(&self, prefix: &str) -> String {
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        format!("{prefix}-{seq}")
    }

    /// Creates a new window inside `workspace_id` rooted at a single leaf pane
    /// bound to `session_id`.
    pub fn create_window(
        &self,
        workspace_id: String,
        window_id: Option<String>,
        pane_id: Option<String>,
        session_id: String,
        title: Option<String>,
    ) -> Result<WindowCreated, String> {
        validate_id("workspace_id", &workspace_id)?;
        validate_id("session_id", &session_id)?;
        let window_id = match window_id {
            Some(id) => {
                validate_id("window_id", &id)?;
                id
            }
            None => self.alloc_id("win"),
        };
        let pane_id = match pane_id {
            Some(id) => {
                validate_id("pane_id", &id)?;
                id
            }
            None => self.alloc_id("pane"),
        };

        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let workspace_exists = state.workspaces.contains_key(&workspace_id);
        let layout_tree_id = if let Some(ws) = state.workspaces.get(&workspace_id) {
            if ws.windows.iter().any(|w| w.window_id == window_id) {
                return Err(format!(
                    "Window '{window_id}' already exists in workspace '{workspace_id}'"
                ));
            }
            if ws.windows.iter().any(|w| contains_pane(&w.root, &pane_id)) {
                return Err(format!(
                    "Pane '{pane_id}' already exists in workspace '{workspace_id}'"
                ));
            }
            ws.layout_tree_id.clone()
        } else {
            format!("tree-{workspace_id}")
        };

        let window = WindowLayout {
            window_id: window_id.clone(),
            workspace_id: workspace_id.clone(),
            title,
            root: PaneNode::Leaf {
                pane_id: pane_id.clone(),
                session_id: session_id.clone(),
            },
            active_pane_id: Some(pane_id.clone()),
        };

        if !workspace_exists {
            state.workspace_order.push(workspace_id.clone());
            state.workspaces.insert(
                workspace_id.clone(),
                WorkspaceLayout {
                    workspace_id: workspace_id.clone(),
                    layout_tree_id: layout_tree_id.clone(),
                    windows: vec![window.clone()],
                    active_window_id: Some(window_id.clone()),
                },
            );
        } else if let Some(ws) = state.workspaces.get_mut(&workspace_id) {
            ws.windows.push(window.clone());
            ws.active_window_id = Some(window_id.clone());
        }

        Ok(WindowCreated {
            workspace_id,
            layout_tree_id,
            window_id,
            pane_id,
            session_id,
            window,
        })
    }

    /// Splits `target_pane_id` inside `window_id` along `direction`, binding
    /// the new sibling leaf pane to `session_id`.
    #[allow(clippy::too_many_arguments)]
    pub fn split_pane(
        &self,
        workspace_id: &str,
        window_id: &str,
        target_pane_id: &str,
        new_pane_id: Option<String>,
        session_id: String,
        direction: SplitDirection,
        ratio_permille: Option<u16>,
    ) -> Result<PaneSplit, String> {
        validate_id("workspace_id", workspace_id)?;
        validate_id("window_id", window_id)?;
        validate_id("target_pane_id", target_pane_id)?;
        validate_id("session_id", &session_id)?;
        let new_pane_id = match new_pane_id {
            Some(id) => {
                validate_id("new_pane_id", &id)?;
                id
            }
            None => self.alloc_id("pane"),
        };
        let ratio = ratio_permille.unwrap_or(500).clamp(100, 900);

        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let ws = state
            .workspaces
            .get_mut(workspace_id)
            .ok_or_else(|| format!("Workspace '{workspace_id}' not found"))?;
        if ws
            .windows
            .iter()
            .any(|w| contains_pane(&w.root, &new_pane_id))
        {
            return Err(format!(
                "Pane '{new_pane_id}' already exists in workspace '{workspace_id}'"
            ));
        }
        let layout_tree_id = ws.layout_tree_id.clone();
        let window = ws
            .windows
            .iter_mut()
            .find(|w| w.window_id == window_id)
            .ok_or_else(|| {
                format!("Window '{window_id}' not found in workspace '{workspace_id}'")
            })?;

        let new_leaf = PaneNode::Leaf {
            pane_id: new_pane_id.clone(),
            session_id: session_id.clone(),
        };
        if !split_node(&mut window.root, target_pane_id, direction, ratio, new_leaf) {
            return Err(format!(
                "Pane '{target_pane_id}' not found in window '{window_id}'"
            ));
        }
        window.active_pane_id = Some(new_pane_id.clone());
        let updated = window.clone();

        Ok(PaneSplit {
            workspace_id: workspace_id.to_string(),
            layout_tree_id,
            window_id: window_id.to_string(),
            pane_id: new_pane_id,
            session_id,
            window: updated,
        })
    }

    /// Closes `pane_id` inside `window_id`, collapsing its parent split or
    /// removing the window if `pane_id` was its final leaf.
    pub fn close_pane(
        &self,
        workspace_id: &str,
        window_id: &str,
        pane_id: &str,
    ) -> Result<PaneClosed, String> {
        validate_id("workspace_id", workspace_id)?;
        validate_id("window_id", window_id)?;
        validate_id("pane_id", pane_id)?;

        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let ws = state
            .workspaces
            .get_mut(workspace_id)
            .ok_or_else(|| format!("Workspace '{workspace_id}' not found"))?;
        let win_idx = ws
            .windows
            .iter()
            .position(|w| w.window_id == window_id)
            .ok_or_else(|| {
                format!("Window '{window_id}' not found in workspace '{workspace_id}'")
            })?;

        let (closed_session_id, remaining_root) =
            remove_pane_from_node(&ws.windows[win_idx].root, pane_id).ok_or_else(|| {
                format!("Pane '{pane_id}' not found in window '{window_id}'")
            })?;

        let updated_window = match remaining_root {
            Some(new_root) => {
                let win = &mut ws.windows[win_idx];
                win.root = new_root;
                if win.active_pane_id.as_deref() == Some(pane_id) {
                    win.active_pane_id = first_pane_id(&win.root).map(str::to_string);
                }
                Some(win.clone())
            }
            None => {
                ws.windows.remove(win_idx);
                if ws.active_window_id.as_deref() == Some(window_id) {
                    ws.active_window_id = ws.windows.first().map(|w| w.window_id.clone());
                }
                None
            }
        };

        if ws.windows.is_empty() {
            state.workspaces.remove(workspace_id);
            state.workspace_order.retain(|id| id != workspace_id);
        }

        Ok(PaneClosed {
            workspace_id: workspace_id.to_string(),
            window_id: window_id.to_string(),
            pane_id: pane_id.to_string(),
            closed_session_id,
            window: updated_window,
        })
    }

    /// Returns a snapshot of all workspaces (or a single workspace if filtered).
    pub fn snapshot(&self, workspace_id: Option<&str>) -> LayoutSnapshot {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let workspaces = match workspace_id {
            Some(id) => state.workspaces.get(id).cloned().into_iter().collect(),
            None => state
                .workspace_order
                .iter()
                .filter_map(|id| state.workspaces.get(id).cloned())
                .collect(),
        };
        LayoutSnapshot {
            protocol: PROTOCOL,
            workspaces,
        }
    }

    /// Resolves `(workspace_id, window_id, pane_id, layout_tree_id)` for each
    /// session currently placed in a daemon-owned pane tree.
    pub fn session_bindings(&self) -> HashMap<String, SessionLayoutBinding> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out = HashMap::new();
        for ws in state.workspaces.values() {
            for win in &ws.windows {
                collect_bindings(
                    &win.root,
                    &ws.workspace_id,
                    &win.window_id,
                    &ws.layout_tree_id,
                    &mut out,
                );
            }
        }
        out
    }
}

fn validate_id(field: &str, value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > 128
        || value.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(format!("Invalid {field}"));
    }
    Ok(())
}

fn contains_pane(node: &PaneNode, target: &str) -> bool {
    match node {
        PaneNode::Leaf { pane_id, .. } => pane_id == target,
        PaneNode::Split { first, second, .. } => {
            contains_pane(first, target) || contains_pane(second, target)
        }
    }
}

fn first_pane_id(node: &PaneNode) -> Option<&str> {
    match node {
        PaneNode::Leaf { pane_id, .. } => Some(pane_id.as_str()),
        PaneNode::Split { first, .. } => first_pane_id(first),
    }
}

fn split_node(
    node: &mut PaneNode,
    target_pane_id: &str,
    direction: SplitDirection,
    ratio_permille: u16,
    new_leaf: PaneNode,
) -> bool {
    match node {
        PaneNode::Leaf { pane_id, .. } if pane_id == target_pane_id => {
            let existing = node.clone();
            *node = PaneNode::Split {
                direction,
                ratio_permille,
                first: Box::new(existing),
                second: Box::new(new_leaf),
            };
            true
        }
        PaneNode::Leaf { .. } => false,
        PaneNode::Split { first, second, .. } => {
            if split_node(
                first,
                target_pane_id,
                direction,
                ratio_permille,
                new_leaf.clone(),
            ) {
                true
            } else {
                split_node(second, target_pane_id, direction, ratio_permille, new_leaf)
            }
        }
    }
}

/// Removes `target_pane_id` from `node`, returning `(closed_session_id, remaining_subtree)`.
fn remove_pane_from_node(node: &PaneNode, target_pane_id: &str) -> Option<(String, Option<PaneNode>)> {
    match node {
        PaneNode::Leaf {
            pane_id,
            session_id,
        } => {
            if pane_id == target_pane_id {
                Some((session_id.clone(), None))
            } else {
                None
            }
        }
        PaneNode::Split {
            direction,
            ratio_permille,
            first,
            second,
        } => {
            if let Some((closed, new_first)) = remove_pane_from_node(first, target_pane_id) {
                let remaining = match new_first {
                    Some(f) => Some(PaneNode::Split {
                        direction: *direction,
                        ratio_permille: *ratio_permille,
                        first: Box::new(f),
                        second: second.clone(),
                    }),
                    None => Some((**second).clone()),
                };
                return Some((closed, remaining));
            }
            if let Some((closed, new_second)) = remove_pane_from_node(second, target_pane_id) {
                let remaining = match new_second {
                    Some(s) => Some(PaneNode::Split {
                        direction: *direction,
                        ratio_permille: *ratio_permille,
                        first: first.clone(),
                        second: Box::new(s),
                    }),
                    None => Some((**first).clone()),
                };
                return Some((closed, remaining));
            }
            None
        }
    }
}

fn collect_bindings(
    node: &PaneNode,
    workspace_id: &str,
    window_id: &str,
    layout_tree_id: &str,
    out: &mut HashMap<String, SessionLayoutBinding>,
) {
    match node {
        PaneNode::Leaf {
            pane_id,
            session_id,
        } => {
            out.insert(
                session_id.clone(),
                SessionLayoutBinding {
                    workspace_id: workspace_id.to_string(),
                    window_id: window_id.to_string(),
                    pane_id: pane_id.clone(),
                    layout_tree_id: layout_tree_id.to_string(),
                },
            );
        }
        PaneNode::Split { first, second, .. } => {
            collect_bindings(first, workspace_id, window_id, layout_tree_id, out);
            collect_bindings(second, workspace_id, window_id, layout_tree_id, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_split_snapshot_and_close_pane_tree() {
        let store = LayoutTreeStore::new();
        let created = store
            .create_window(
                "ws-1".into(),
                Some("win-1".into()),
                Some("pane-agent".into()),
                "term-1".into(),
                Some("Agent Workspace".into()),
            )
            .unwrap();
        assert_eq!(created.layout_tree_id, "tree-ws-1");

        let split = store
            .split_pane(
                "ws-1",
                "win-1",
                "pane-agent",
                Some("pane-shell".into()),
                "term-2".into(),
                SplitDirection::Horizontal,
                Some(600),
            )
            .unwrap();
        assert_eq!(split.pane_id, "pane-shell");

        let bindings = store.session_bindings();
        assert_eq!(bindings.len(), 2);
        assert_eq!(bindings["term-1"].pane_id, "pane-agent");
        assert_eq!(bindings["term-2"].pane_id, "pane-shell");
        assert_eq!(bindings["term-2"].layout_tree_id, "tree-ws-1");

        let snap = store.snapshot(Some("ws-1"));
        assert_eq!(snap.protocol, PROTOCOL);
        assert_eq!(snap.workspaces.len(), 1);
        assert_eq!(snap.workspaces[0].windows.len(), 1);
        assert!(matches!(
            snap.workspaces[0].windows[0].root,
            PaneNode::Split {
                direction: SplitDirection::Horizontal,
                ratio_permille: 600,
                ..
            }
        ));

        let closed = store.close_pane("ws-1", "win-1", "pane-shell").unwrap();
        assert_eq!(closed.closed_session_id, "term-2");
        assert!(matches!(
            closed.window.as_ref().unwrap().root,
            PaneNode::Leaf { ref pane_id, .. } if pane_id == "pane-agent"
        ));

        let closed_last = store.close_pane("ws-1", "win-1", "pane-agent").unwrap();
        assert!(closed_last.window.is_none());
        assert!(store.snapshot(None).workspaces.is_empty());
    }
}
