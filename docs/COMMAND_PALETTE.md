# Command palette

The palette is a lazy-loaded entry point to Waylode's existing stores, dialogs and
views. Open it with Cmd/Ctrl+K, the native menu, or the status bar. App handles the
first keyboard/event request before the component exists; subsequent requests use
the mounted palette. Clone and Rebase delegate to the same App functions as the
native menu.

## Ownership and extensions

- `src/lib/palette/model.ts`: typed item contract, local relevance ranking, validated optional history and action outcomes.
- `src/lib/palette/catalog.ts`: global/repository commands, contextual availability,
  navigation from `VIEW_REGISTRY`, and host dialog callbacks. All sections get a
  command, including sections without an explicit palette label.
- `src/lib/palette/modes.ts`: the ten modes and bounded query parsing.
- `src/lib/palette/match.ts`, `wording.ts`: scoring and highlighting; synonyms,
  word forms and spelling.
- `src/lib/palette/files.ts`, `prepare.ts`: asking the native file index, and having
  it built before the palette opens. `src-tauri/src/palette/` is the index.
- `src/lib/palette/results.ts`, `suggest.ts`: rows for each kind of result, the mixed
  list, and what is offered before anything is typed.
- `src/lib/palette/search.ts`: the symbol, workspace and text IPC adapters under
  one debounced, deadline-bound lifecycle; exact workspace registry resolution.
- `src/lib/components/CommandPalette.svelte`: presentation, selection, paging,
  focus, request lifecycle and execution. It derives rows from live repository state.
- `src/App.svelte`: lazy loading and host-owned dialog state.

Add an application action to `buildCommands` with a stable ID, label, category,
optional description/keywords/shortcut, explicit availability reason, and a callback
to its existing owner. Return asynchronous mutation outcomes so refusal is visible.
Set `keepOpen` for a search-mode transition; set `closeBefore` for a follow-on dialog.
The latter removes the palette and waits for Svelte's DOM update before opening the
dialog, preventing focus restoration from stealing focus back. All other actions
close only on successful completion. Reopening during an accepted action is allowed,
but execution remains locked until that action settles, and its old completion
cannot close the newly opened palette.

Navigation to an application view or section belongs in `VIEW_REGISTRY`; do not
create a parallel view list. All 11 sections across the 5 views (Manvi has none of its own; Work: Dashboard, Remote, Tasks; Code: Explorer, Map; History: Graph (with its HEAD moves and Suspects lists), Diff; Insights: Pulse, Coverage, Health, Storage — Health includes the secrets scan) receive navigation commands automatically. Search and Blame are toggles inside Code's Explorer rather than sections, so their two commands (`Open Search — …`, `Open Blame — …`) are written out beside the generated ones and open Explorer with the toggle on. The reflog folded into History's Graph as its *HEAD moves* list, so its command, `Open Reflog — HEAD movements and recovery points`, is written out the same way and opens Graph on that list. Suspects folded the same way, as Graph's *Suspects* list; its command, `Find regression suspects — which commit broke this symbol`, keeps its id (`history:suspects`) and opens Graph on that list with the symptom field focused. Repository management includes tab grouping actions (*Group All Repositories by Parent Folder*, *Collapse Inactive Repository Groups*, *Collapse Inactive Tabs in Groups*, *Toggle Collapsing Active Shells in Inactive Tabs*, *Expand All Repository Groups*, *Ungroup All Repositories*). Host-owned dialogs receive callbacks via
`PaletteHostActions`. A host missing a callback gets an unavailable command with
an explanation.

## Search and state contracts

| Prefix | Source | Completeness |
| --- | --- | --- |
| none | All of the below except `%`, `::` and `?`, a few rows of each under a heading | *All n matching …* opens the mode with the rest; a source that failed is named under the list |
| `>` | Command catalog and open/recent repositories | All matched commands, paged by 50 |
| `/` | `cmd_palette_files` | Every tracked/untracked non-ignored path, a page at a time with the full count; the backend rejects inventories above its file cap |
| `"` | `cmd_search_content`, literal text | The first 200 matches; a capital letter makes the case count; an early stop is said |
| `%` | Open tabs, recent paths and tab actions | Bounded by the workspace store's existing limits |
| `#` | Active repository's loaded graph commits | Loaded history only; older history and unavailable history are disclosed |
| `@` | Active repository's branch snapshot | Current branch and unavailable checkout states are explained |
| `:` | `cmd_codeintel_search` | Producer counts, truncation and incomplete-walk notices retained |
| `::` | `cmd_workspace_search` plus `cmd_workspace_list` | Producer ranking, unavailable repositories and truncation retained |
| `?` | Mode descriptions, shortcuts and Map navigation | Help text is itself searchable; selecting a mode stays open |

### The engine

Files are ranked in Rust (`src-tauri/src/palette/`), and everything already held
in the page (commands, branches, commits) in TypeScript
(`src/lib/palette/match.ts`). Ranking a few hundred rows takes a fraction of a
millisecond, less than asking the backend to do it. Both sides score on one scale,
in tiers 100 apart, so the mixed list can order one kind against another. Length,
usage and context add less than one tier: a file you just opened never outranks
the file whose name you typed.

The native index keeps up to four repositories' paths. The page has it built
shortly after a repository settles on screen, and each query names the state of
the working tree it was asked in. A listing from an earlier state still answers at
once, marked `stale`; the page then has it rebuilt and asks again. Typing another
letter searches only what matched before it. Memory pressure and idle trimming
drop the indexes.

Queries accept, in any order:

- several words, all of which must match;
- letters off word starts (`qckcmt`, `cmdplt`);
- for files, a place (`model.ts:42`, `model.ts:42:7`, `#L42`, `(42,7)`), an
  extension (`*.ts` or `ext:ts`) and words to leave out (`!test`);
- for commands, other words for the same thing (`preferences`, `undo`), other
  forms of a word (`committing`) and filler (`how do i …`).

A misspelt word is repaired when nothing has it in one piece: to a word used in
the repository's paths for files, or in a command for commands. The palette says
what it is showing instead. Where the letters also read as an abbreviation
(`gitrdr`), only a one-letter slip is repaired. A repaired command scores half, never
lets Enter skip the wait for files, and takes a second Enter when it would change the
repository at once (fetch, pull, push, stage, stash, check out). A word that goes on
past a known one is left alone: `pusher` is not `push`. Branch and commit names are
never guessed. The Rust
and TypeScript edit distances are held to one table,
`src-tauri/src/palette/spelling_cases.json`.

With nothing typed, the list starts with what the repository's state calls for
(conflicts, uncommitted files, commits to push or pull), then recently used
commands and the files being worked on.

### Keys

| Key | Does |
| --- | --- |
| `↵` | Runs or opens the row |
| `⌘↵` / `Ctrl+Enter` | Opens the file, symbol or match in your editor, at its line |
| `⇧↵` | Copies the row's path, name or hash |
| `↑` in an empty field | Brings back earlier queries from this session |
| `Ctrl+N` / `Ctrl+P` | Moves down and up |

File rows from the previous query stay until the next answer, so the list does not
blink. An Enter pressed in between waits for the answer and then opens its best
match; typing or moving cancels it. It never runs a command that was not under the
highlight when Enter was pressed. A command named by its first letters does not
wait. Symbols and text, which take longer, are added below the rest, so no row
moves when they arrive.

Queries are capped at 256 characters. Symbol, workspace and text searches debounce
for 180 ms and have a 12-second UI deadline; file search does neither, and sends
one request at a time, always for the latest text. A text search is stopped when
the query changes. The symbol and workspace commands accept no cancellation: one
already running may finish after the UI has moved on, and is ignored.

History uses the existing `gitpulse_palette_frecency` key, migrates legacy numeric
counts, validates parsed values, and retains the most recent 120 records. It rejects
oversized stored blobs. Blocked local storage and quota errors retain session-only
functionality. Only completed actions enter history; search-mode changes, disabled
actions, cancellation and refusal do not.

Repository mutations continue through `repoStore` and existing native policy gates.
Palette availability is a usability check, not a replacement for backend validation.
Workspace symbols resolve an exact unique registry name to its root and verify the
active repository after opening. An unresolved, ambiguous or failed target never
falls through to selecting that path in the previous repository.

## Regression evidence

Before implementation, the rendered harness reproduced these four failures:

1. A Help mode action closed the palette.
2. An older symbol request replaced a newer completed result.
3. A failed workspace search rendered as no matching results.
4. Selecting a workspace symbol left the original repository active.

The same cases now pass. The harness additionally checks bounded/paged rendering,
full-inventory file search, the mixed list, Enter typed ahead of an answer, typo
repair, copy and editor keys, duplicate execution,
failed navigation and mutation outcomes, disabled states, malformed history, IME,
keyboard navigation, focus restoration, prompt handoff and cold-start event wiring
(the App source contract). Unit tests exercise provider
timeouts/retry/cancellation, corrupt storage, registry ambiguity, command coverage
of every view/section, and callback routing to existing stores.

Run:

```sh
bun run test -- src/lib/palette src/lib/components/CommandPalette.test.ts src/lib/components/CommandPalette.tools.test.ts src/App.test.ts
bun run test:browser -- --harness palette
bun run test:webkit -- --harness palette
bun run check
bun run coverage
bun run check:ipc
bun run check:types
bun run build
```

The browser harness mounts production components with explicit IPC fixtures; it
does not perform Git operations against real repositories. WebKit exercises the
macOS rendering engine. These checks do not prove an installed Tauri build's native
menu dispatch, file editor navigation, signing or release readiness.

Svelte lifecycle cleanup follows the [official effect documentation](https://svelte.dev/docs/svelte/$effect).

### Measured on December 25, 2026

Generated paths, release build of the index alone on a 4-core Linux container; IPC
and `git ls-files` are not included. "Before" is the page's old ranking of the same
100,000 paths in Node on the same machine, per keystroke on the thread that draws.

| | Before | Now, 100,000 files | Now, 200,000 files |
| --- | --- | --- | --- |
| Median keystroke | 117–150 ms | 2.4 ms | 2.8 ms |
| Slowest keystroke | 156–247 ms | 8.0 ms | 15.5 ms |
| Building the index | none | 31 ms | 69 ms |

The slowest case found is a three-word abbreviation over 200,000 paths of 143
characters that all contain its letters: 233 ms, off the drawing thread. The native
macOS app was not run for this change.

### Verified on September 9, 2026

- Full frontend/coverage run: 396 files passed; 5,224 tests passed and one existing
  test skipped. Coverage: 94.08% statements, 88.68% branches, 95.68% functions,
  96.05% lines; all configured thresholds passed.
- Palette browser harness: 44/44 in Chrome and 44/44 in macOS WKWebView. Existing
  diagnostics browser harness: 24/24. Dark desktop and light 390px layouts inspected.
- Svelte and TypeScript checks: zero errors/warnings. IPC command and wire contracts
  passed. Production frontend build passed with its large-bundle warning.
- The palette's production code is 660 lines across four owners, replacing the
  former 753-line component. Tests and documentation expand the overall patch.
- Rust tests, packaged Tauri installation, real Git mutations and release/signing
  checks were not run: this change modifies the frontend and browser harness only.
