# Changes: parity with the Svelte view

What `waylode-gpui-changes` does of `DiffViewer.svelte`, `UnifiedPatchView.svelte`,
`DiffFileRail.svelte`, `DiffHistoryGraph.svelte`, `ImageDiffViewer.svelte`, the
panels they hold, and the modules of `src/lib/diff` behind them. The Svelte app
still ships; nothing here replaces it yet.

**The host adapter is pending.** There is no `waylode.rs`. `ChangesBackend` has
one method per `cmd_*` the Svelte views call, and only the in-memory backend
implements it. The views have been driven by tests in a headless window, never
against a real repository and never looked at on a screen.

States: **ported** works as in Svelte apart from the differences listed below,
**partly** lacks what is named, **missing** is not there and has no control.

## Components

| Svelte | State | What is missing or different |
| --- | --- | --- |
| `DiffViewer`: unified and split rows, word diff, tones, gutter, file and hunk headers, context strip, map | partly | Code cannot be selected as text with the pointer. Picked lines and the whole patch can be copied. |
| `DiffViewer`: pick lines (boxes, drag, keys), stage, unstage, discard hunks and lines, undo | ported | The undo is a bar under the diff for 30 seconds, not a toast. |
| `DiffViewer`: stage, unstage, discard a file | ported | After a discard that was saved as a stash, the same bar offers Undo. |
| `DiffViewer`: more lines above and below a hunk | ported | |
| `DiffViewer`: find, match case, regular expression, next and previous | partly | See "Patterns" below. The app-wide page search does not drive it. |
| `DiffViewer`: ignore whitespace, merge parent, wrap, syntax, viewed | ported | Wrapping has no limit of 4,000 rows: wrapped rows are virtual here. |
| `DiffViewer`: large and partial diffs | ported | 300,000 lines are drawn at most, color stops at 60,000, and a partial diff cannot be staged, as in Svelte. |
| `DiffViewer`: review comments, drafts, drawer, batches to an agent | partly | The host supplies the ways to an agent (`set_outlet`). Without one the comments can be written but there is no button that sends. "Clear all" asks first; Svelte does not ask. |
| `DiffViewer`: AI review of the working tree | ported | |
| `DiffViewer`: Git LFS pointers, previews, pull with progress | ported | |
| `DiffViewer`: impact of the file, confidence filter, symbol of the hunk, callers and callees, go to definition | partly | "suspects" opens that page without naming the symbol (see below). Going back from a definition to the same place in the diff is missing. The reads follow the repository, not the live index counter. |
| `DiffViewer`: pop out | missing | Needs a window from the host. |
| `DiffViewer`: agent commit menu | missing | |
| `DiffViewer`: language logo | missing | One file icon for all. |
| `DiffViewer`: file list opens again when a file of the working tree is read | missing | A hidden list stays hidden until it is asked for. |
| `BlastRadiusPanel` | partly | The summary, hops, caveats and what the engine reported. No notice for a missing tool and no links from its names. |
| `DiffFileRail`: list, tree, filter, viewed, comment counts, resize, History and Turns tabs | partly | The markers of an unsaved preview are missing. Names sort by digits and letters, not by the rules of a language. |
| `DiffHistoryGraph`: lanes, refs, paging, open, compare, working tree, keys | ported | The fields for filtering are in another surface; the host passes them on (`set_history_filters`). "Clear filters" reaches the host in the same way. |
| `DiffHistoryGraph`: card of a commit | partly | The pull request of the commit is missing. |
| `ImageDiffViewer`: 2-up, swipe, onion skin, canvases, one side missing or unreadable, SVG as artwork or text | partly | An SVG that names other files is refused. Formats GPUI cannot decode (AVIF among them) say so. |
| `UnifiedPatchView`: files, fold, filter, viewed, line steps, ranges, comments, drafts, files fetched on demand | ported | Review threads are placed here and drawn by a closure of the host. |
| `TurnCheckpointsPanel` | ported | |
| `AiReviewPanel` | ported | |

## Modules of `src/lib/diff`

Ported, with tests drawn from theirs; several cases often share one test: `aiReview`, `contextSource`,
`fileRail`, `gitPaths`, `historyRail`, `lfsPointer`, `minimap`, `outline`,
`patchBuilder`, `railRows`, `reviewComments`, `rowModel`, `symbolGroups`,
`turnCheckpoints`, `unifiedPatch`, `viewedFiles`, `wordDiff`. Where
`waylode_gpui_views::diff` already had the rule, it is used and not copied; `outline`
and `rowModel` come from there and are tested here only through the view.
`commitPick` is part of the view and is tested there.

`highlight` is ported in part: colors come from `cmd_syntax_highlight` alone.
The tokenizer that Svelte falls back on is not here, so code whose colors
cannot be read is plain, and the tooltip of Syntax says why.

Not here, because no component above uses them: `checkAnnotations`,
`commitFilesNotice`, `conflict`, `conflictPresentation`, `conflictSession`,
`pullRequestFiles`, `remoteDiffModel`. They belong to pull requests, commit
details and the editor.

## Differences to know about

- **Patterns.** Find uses the Rust `regex` crate. It has no lookaround and no
  backreferences; such a pattern is called a bad pattern. In return no pattern
  can run for ever.
- **A failed read.** When a diff on screen is read again and that fails, the
  old rows stay under a message that says so. Svelte replaces them.
- **Stored marks and comments** are written as an ordered list. The form of the
  Svelte app is read as well, but the Svelte app cannot read the new one.
- **The card of a commit** checks that commit alone for freshness, when it opens.
- **Smaller wire types.** Policy results, code map answers and commit details
  hold only the fields that are shown.
- **Suspects.** `kit::Destination` cannot carry a symbol name, so the page opens
  without one.
- **Keys.** They are fixed in `bind_keys`. The app's own key map is not read.
