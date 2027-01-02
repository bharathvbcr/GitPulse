# Files: parity with the Svelte view

What `waylode-gpui-files` does of the Code page: `FileViewer.svelte`,
`BlameViewer.svelte`, `ContentSearch.svelte`, `src/lib/components/files/**` and
the modules of `src/lib/files`. The Svelte app still ships; nothing here
replaces it yet.

**The host adapter is pending.** There is no `waylode.rs`. `FilesBackend` has
one method per `cmd_*` the Svelte view calls, and only the in-memory
`MemoryBackend` implements it. The view has been driven by tests, never against
a real repository and never looked at on a screen.

States: **ported** works as in Svelte apart from the differences listed,
**partly** lacks what is named, **missing** is not there and has no control.

`FilesView` is the page. The Lappi tree's editor, margin, guards, diff view and
file history (`waylode_gpui_views::explorer`) are used as they are, so what they
lack is lacking here too.

## Components

| Svelte | State | What is missing or different |
| --- | --- | --- |
| `FileViewer.svelte`: page, panes, drafts, browsing a folder | partly | No "Back to diff" strip. A folder is left only once its edited files are saved or closed: the web view keeps their drafts. |
| `FileTreePanel.svelte`, `FileTreeColumn.svelte` | partly | No "Open in the dock" or "Open beside the terminal". Files cannot be dragged to a terminal. Icons are by kind of file, not language logos. |
| `ExplorerRail.svelte` | ported | |
| `ExplorerOpenTarget.svelte` | missing | Clicked files always open on this page. |
| `ContentSearch.svelte` | ported | Finds only, as in Svelte. Replacing is per file, in the editor. |
| `EditorGroup.svelte`, `EditorTabMenu.svelte` | ported | |
| `CodeViewer.svelte` | partly | No word wrap, font zoom, shown whitespace, command menu or "Tab moves focus" switch (Escape, then Tab, leaves the editor). The outline does not count callers and callees. Only the current match is marked, and matches are not on the overview. |
| `EditorSuggest.svelte` | missing | No word suggestions. |
| `LanguageGuards.svelte` | partly | The checks are the explorer's `Guards`. They have not been compared rule by rule with `src/lib/files/guards`. |
| `EditorConflictBanner.svelte` | partly | The two sides are compared by line; changed words are not marked. |
| `EditorGoneBanner.svelte` | ported | |
| `EditorDiffPane.svelte` | partly | One layout, side by side. The whole diff can be sent to an agent, one change cannot. A line does not open the file there. |
| `FileHistoryPanel.svelte`, `FileHistoryMenu.svelte` | partly | The actions on a version stand above it, not in a menu on each commit. No filter of the loaded commits. "Open commit on the History page" goes to the commit, not to this file in it. |
| `BlameViewer.svelte` | partly | No "Suspects" button. Times are UTC. |
| `LivePulseDashboard.svelte` | partly | No list of working agents and no "Open this conversation": nothing here knows the threads. A file an agent wrote is marked when the host calls `note_agent_edit`. |
| `MediaViewer.svelte`, `StructuredPreview.svelte`, `TextFormatViewer.svelte`, `BinaryFormatViewer.svelte` | ported | They choose the viewers below. |
| `MarkDevViewer.svelte` | partly | No "Open in MarkDev". Formulas are always shown as their source; the setting that typesets them is not read. |
| `HtmlPreviewViewer.svelte` | missing | There is no web view. HTML opens as source, and "Open in default application" shows the page. |
| `SvgPreviewViewer.svelte` | partly | No "Copy SVG as PNG". Animation and scripts do not run, and outside files are left out and counted. |
| `TableView.svelte`, `TableGrid.svelte` | ported | |
| `JsonTreeView.svelte` | ported | |
| `NotebookView.svelte` | ported | HTML output is named, not drawn, as in Svelte. All cells are in one list, so there is no "Show more cells". |
| `ArchiveView.svelte` | ported | |
| `HexView.svelte` | ported | |
| `AssetViewer.svelte` | partly | Facts, listings, textures and bytes. What the next two rows lack. |
| `MediaPlayer.svelte` | missing | No sound or video, and no sample of a font. The view says so and offers another app. |
| `ModelCanvas.svelte` | missing | 3D models are not drawn. The view says so. |
| `MarkDevLogo.svelte` | missing | Decoration. |

## File operations

| Operation | State |
| --- | --- |
| New file, new folder | ported. Git keeps no empty folder, so a new folder gets a `.gitkeep`. |
| Rename, move | ported. Open tabs and drafts go with the file. |
| Delete | ported. Asks first and says what Git can bring back. A tab with a draft stays. |
| Duplicate, move to the trash | not in the Svelte view either, and there is no command for them. |
| Stage, unstage, discard, discard all, delete new files | ported. Discards ask first, from the host's own list. |
| Undo a discard | ported. The undo is a strip in the view, because kit toasts carry no action. |
| Save, overwrite, reload, save as a new file | ported. A save names the version it replaces; a changed file is never overwritten unasked. |
| Restore a file at a commit | ported. Asks when Git has no copy of what is there. |
| Open in the editor, the default application, the file manager, the web | ported |
| Add to the context tray | partly. The tray lives in the web view and no command reaches it. A host that has none gives its reason in `tray_unavailable`. |
| Send a file, lines, an edit request or a diff to an agent | ported |
| Warning that an agent is at work before a discard | missing |

## Rules ported with their test cases

`src/model` holds the rules of `agentFileActivity`, `discardFlow`,
`discardPreview` (without working agents), `editorTabs`, `editorTabPersist`, `explorerLens`,
`explorerSearchField`, `fileHistory/textDiff`, `fileHistory/webPage`,
`fileOps`, `filePaneLayout`, `fileQuery`, `fileStatus`, `fileTree`,
`fileTreeColumn`, `hexDump`, `markdownLinks` and the previews. `editorGroups`
and the margin are in `waylode-explorer`.

Different on purpose:

- Open tabs are always stored. The web view refuses a save that would lose tabs
  unless it was a close, by an epoch in the record; that epoch is not kept here.
- `gitpulse_editor_tabs_v1`, `gitpulse_file_tree_column`,
  `gitpulse.explorer.livePulse` and `waylode.editor.margin` keep their web names
  and shapes, but this is another store: nothing is carried over by itself.

## What the tests do not show

They run in a headless window that measures text but does not draw it. Colours,
fonts, icons, dragging with a real pointer, a screen reader and large real
repositories have not been tried. Dragging a tab or a divider has no test; the
keys that do the same have.
