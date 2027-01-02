# Waylode Architecture

[Documentation index](README.md) · [Contributing](../CONTRIBUTING.md) · [Module integration](MODULE_INTEGRATION.md)

Waylode is built as a local-first native desktop client combining a **Rust backend (Tauri 2)** with a **Svelte 5 + TypeScript frontend**.

**Product stack.** [DevCouncil](https://github.com/bharathvbcr/DevCouncil) is
**components and modules**. [Manvi](https://github.com/bharathvbcr/Manvi) wraps
them into a coding-agent harness. Waylode uses **Manvi** for policy, workbench,
and agent hosting, and **DevCouncil components** (`devmap` CLI and crates,
verification reads) for code intelligence. Modules stay independently
updatable; this app takes only the subset it needs. See
[Module integration](MODULE_INTEGRATION.md).

```mermaid
flowchart TB
    subgraph Frontend["Svelte 5 + TypeScript Frontend"]
        direction TB
        UI["Views & Components (11 Sections)<br/><code>src/lib/components/</code>"]
        Stores["State & Mutation Stores<br/><code>src/lib/stores/</code>"]
        Registry["View Registry & Routerless Nav<br/><code>src/lib/views/</code>"]
        Canvas["Canvas 2D Rendering<br/><code>src/lib/canvas/</code>"]
        Async["Async Guards & Cancellation<br/><code>src/lib/async/</code>"]
        
        UI --> Stores
        UI --> Canvas
        Stores --> Async
        Registry --> UI
    end

    subgraph IPC["Tauri 2 IPC Seam (snake_case ↔ camelCase)"]
        direction TB
        Invoke["<code>invoke('cmd_*', args)</code>"]
        ContractCheck["662 Handlers Enforced by <code>check:ipc</code>"]
        Invoke -.-> ContractCheck
    end

    subgraph Backend["Rust Backend (Tauri 2 / Rayon)"]
        direction TB
        CmdRegistry["Command Registry (662 Handlers)<br/><code>src-tauri/src/commands/</code>"]
        
        subgraph Subsystems["Core Subsystems & In-Process Modules"]
            GitEngine["Git Engine & Sandbox<br/><code>src-tauri/src/engine/</code>"]
            GraphSolver["Graph Solver & Nogap Bounds<br/><code>src-tauri/src/graph/</code>"]
            Analyzers["Analyzers (LOC, Coverage, Health)<br/><code>src-tauri/src/analyzer/</code>"]
            SecretsScanner["Secrets Scanner (in-process, Kingfisher deep scan)<br/><code>src-tauri/src/secrets/</code>"]
            AIEngine["AI Phrasing & Commit Brief<br/><code>src-tauri/src/ai/</code>"]
            StorageAuditor["Storage Auditor & History<br/><code>src-tauri/src/storage/</code>"]
            OpsPlanner["Ops Planner & Releases<br/><code>src-tauri/src/ops.rs</code>"]
            PtyTerminal["PTY Lifecycle & Terminal<br/><code>src-tauri/src/terminal/</code>"]
            Grants["Policy Grants & Overrides<br/><code>src-tauri/src/grants/</code>"]
            Ledger["Event Ledger & Provenance<br/><code>src-tauri/src/ledger/</code>"]
            MCP["MCP Read Surface<br/><code>src-tauri/src/mcp/</code>"]
            HarnessBridge["Harness Policy Client<br/><code>src-tauri/src/harness/</code>"]
            WorkbenchBridge["Workbench Command Bridge<br/><code>src-tauri/src/workbench.rs</code>"]
            DevmapSubsystem["DevMap Gate & Query Subsystem<br/><code>src-tauri/src/devmap/</code>"]
            Manvi["Manvi Orchestration Pane<br/><code>src-tauri/src/mavi/</code>"]
            Isolation["Runtime Isolation & Sandboxing<br/><code>src-tauri/src/isolation/</code>"]
            Enterprise["Enterprise Policy & Headless CLI<br/><code>enterprise_*/ · cli/ (wl)</code>"]
            Browser["Browser Pane & Firebase<br/><code>browser/ · firebase/</code>"]
            Campaigns["Campaign DAGs & Build Cache<br/><code>campaigns/ · build_cache/</code>"]
            VendoredDevCouncil["Vendored Crates (20 crates)<br/><code>src-tauri/vendored/</code><br/><code>dc-* · devmap-* · mcp-negotiation · markdev-*</code>"]
        end
        
        CmdRegistry --> Subsystems
    end

    subgraph External["Local System & Sidecars"]
        direction TB
        subgraph ManviSidecar["Manvi Sidecar"]
            ManviHost["<code>manvi serve --posture host</code><br/>(NDJSON stdio: policy ladder & workbench API)"]
        end
        subgraph DevCouncilExternal["DevCouncil Tools & Daemon"]
            DevMapCLI["<code>devmap</code> CLI (build, search, impact)"]
            DevMapDaemon["<code>devmap serve</code> (background watcher socket)"]
        end
        subgraph HostTools["Host Tools & Services"]
            LocalGit["<code>git</code> CLI"]
            LocalGh["<code>gh</code> CLI (GitHub)"]
            LocalLLM["Local LLMs on Loopback (Ollama / LM Studio)"]
        end
    end

    Async --> Invoke
    Invoke --> CmdRegistry
    GitEngine --> LocalGit
    Analyzers --> LocalGit
    Analyzers --> LocalGh
    Analyzers --> LocalLLM
    OpsPlanner --> LocalGh
    HarnessBridge <-->|NDJSON Stdio| ManviHost
    WorkbenchBridge <-->|IPC request| ManviHost
    DevmapSubsystem <-->|CLI invocations| DevMapCLI
    DevmapSubsystem <-->|Socket probe| DevMapDaemon
    VendoredDevCouncil -.->|In-process read| DevmapSubsystem
```

---

## 1. Frontend Architecture

### Routerless View Architecture
Waylode does not use a virtual DOM router. Views are members of the `ViewTab` union defined in [`src/lib/repos/persist.ts`](../src/lib/repos/persist.ts).

```mermaid
flowchart LR
    Persist["<code>ViewTab</code> Union<br/><code>persist.ts</code>"] --> ViewRegistry["<code>VIEW_REGISTRY</code> Record<br/><code>viewRegistry.ts</code>"]
    ViewRegistry --> HeaderTabs["Header Tab Bar<br/><code>ViewTabBar.svelte</code>"]
    ViewRegistry --> NativeMenu["OS Native Menu<br/><code>src/lib/desktop/</code>"]
    ViewRegistry --> CommandPalette["Command Palette<br/><code>CommandPalette.svelte</code>"]
    ViewRegistry --> AppRender["Render Branch<br/><code>App.svelte</code>"]
```

Every view is registered in [`src/lib/views/viewRegistry.ts`](../src/lib/views/viewRegistry.ts). TypeScript enforces that adding a view requires:
1. Adding the identifier to the `ViewTab` union in `persist.ts`.
2. Adding its metadata to `VIEW_REGISTRY` in `viewRegistry.ts`.
3. Adding the render branch in `App.svelte`.

The native menu is built in `src-tauri/src/desktop/menu.rs` during Tauri startup.
`actions.rs` parses IDs, `desktop/mod.rs` emits `gitpulse-menu`, and
`nativeActions.ts` dispatches to App's handlers. Section navigation uses a
native projection of `viewRegistry.ts`, with a bidirectional ID/label contract
test. It calls `setActiveTab(view, section)` and reveals the repository pane
when Fleet is open. App and RepoTabBar share platform-aware native shortcut
ownership in `webviewShortcuts.ts`. Cmd/Ctrl+1–9 select repository tabs
(`REPO_TAB_BINDINGS`, nine `repo-tab-N` ids; 9 is the last tab), so the views
take ⌥⌘1–4 on macOS and Ctrl+Shift+1–4 elsewhere (`VIEW_TAB_BINDINGS_MACOS` /
`_OTHER`; Ctrl+Alt is AltGr on many layouts; **Work** stays on `F10`, while digits 1–4 select **Code**, **History**, **Insights**, and **Manvi**). `menuStateStore.ts` derives availability,
checks, labels and optional status-icon contents from the existing stores.
`menuSync.ts` serializes and coalesces updates to `cmd_set_menu_state`; Rust
validates the payload and updates menu/tray objects on the GUI thread. An action
id Rust does not know is refused by name, and `menuSync.ts` resends without it.
Events
capture repository identity and `menuCommands.ts` revalidates context after
prompts. Git work remains in the guarded `repoStore` mutation owner, which also
publishes activity for menu state and bounded quit waits. With the icon enabled,
window close hides the main window; icon removal reveals it before removing the
escape path. `popover.rs` owns a separate, lazily created status window anchored
under the tray icon. Its `status.html` / `StatusApp.svelte` entry receives validated
presentation snapshots and routes a limited set of actions to the existing main
webview. It creates no repository store or polling loop. The status capability
grants only event listen/unlisten; its snapshot/action/resize commands validate
the calling window and action context. `StatusPopover.svelte` renders compact
metric cards, insight chips, navigation/utility shortcuts and expandable details.
See [macOS menus](MACOS_MENUS.md).

### Workspace surfaces

**Fleet** ([`src/lib/components/FleetView.svelte`](../src/lib/components/FleetView.svelte)) is deliberately outside that registry. A `ViewTab` is stored on the *active repository's* session and its panel content is keyed on `currentPath` (in `ViewSectionPanel`); Fleet answers a question about the whole workspace, so being a view would both scope it wrongly and destroy and rebuild it on every repository switch.

It therefore lives beside the repository pane rather than inside it, and the two are swapped by **hiding, never unmounting** — the repository subtree holds the live terminal PTY, which dies with its pane. Its open state is a UI preference in `interfaceStore`, not part of the persisted workspace blob, so remembering it does not require a workspace schema bump (which would make an older build fall back to legacy keys and lose the user's tabs). Because none of the registry machinery covers it, [`scripts/fleet-surface-contract.test.ts`](../scripts/fleet-surface-contract.test.ts) pins its three entry points, its Rust/TypeScript action-id agreement, and the hide-don't-unmount rule.

Its data is tiered by cost, and the tier boundary is visible to the reader:

| Tier | Source | Cost per repository | When |
| --- | --- | --- | --- |
| 0 — changes, sync, conflicts, stash, parked operation, watch | `repoStore.repoFacts()`, already hydrated | none | always, reactively |
| 1 — worktrees, agent sessions, commit rhythm, last activity | `cmd_fleet_snapshot` (rayon, one round trip) | 2 `git` spawns, 3 for a repository quiet all quarter | when the repository set changes |
| 2 — lines of code, language mix, storage, dependency audit, coverage | the same commands the Storage/Health/Coverage views run | seconds to minutes | explicit scan only |

**The commit-rhythm probe** (`fleet_commit_stats`) is the one piece of Tier 1 that reads history. It walks a bounded number of commits — `MAX_FLEET_COMMITS`, currently 20,000 — with `git log -n <cap> --format=%ct%x1f%ae` and buckets them into rolling 24-hour spans in Rust. Two decisions in it are load-bearing:

- **It is bounded by count, not by `--since`.** `git log --since` *prunes*: it stops descending a parent chain at the first commit older than the cutoff, so one out-of-order committer date — a cherry-pick, an imported history, a skewed clock — hides every genuine in-window commit behind it and reports the short answer as a complete one. Reproduced against git 2.50 and pinned by `commit_stats_survive_an_out_of_order_commit_date`. Reading by count is exact for any history shape and took 90 ms for 20,000 commits on a 200,000-commit repository (against 810 ms for that history in full; single manual observation, not an automated benchmark baseline). Hitting the cap sets `truncated`, which makes every count a floor.
- **Every repository in one sweep shares an `anchor_epoch`.** The Fleet Pulse chart sums the per-repository series bucket for bucket, which is only meaningful if bucket 40 covers the same span on every row. The anchor is taken once in `fleet_snapshot` and passed down, and it rides on both the snapshot and each facet so a consumer can check the windows agree rather than assume it — `fleetPulse` counts a row whose window disagrees as `mismatched` rather than adding it at the wrong offset.

Buckets are rolling 24-hour spans rather than local calendar days because the backend has no timezone of its own; picking one would file a commit under a different day than the per-repository Pulse view, which *does* bucket by local calendar day.

`cmd_fleet_snapshot` is deliberately narrower than `cmd_insights_snapshot`: the latter probes every worktree for a parked operation, counts dirty files in up to 32 of them, and cross-scans up to 16 for colliding paths — correct for one repository on screen, and several hundred subprocesses across a workspace. Tier 2 results are cached per repository in that repository's own ledger (`fleet_metrics`), each family carrying its own value *and* its own timestamp, and are read back with a read-only, no-create SQLite open so rendering a row for a repository in the recents list never writes a `.devcouncil/` directory into it. The language scan additionally caches its per-language breakdown in `fleet_languages`, a separate table rather than columns on `fleet_metrics` — the ledger applies its schema with `CREATE TABLE IF NOT EXISTS` and has no `ALTER TABLE` path, so a new table degrades cleanly on an existing ledger where new columns would not. `FleetLanguageStat` mirrors `RepoLanguageStat` field for field, held there by `LanguageStatContract` in `src/lib/fleet/languages.ts`, so cached rows fold through the same `pickLanguageBarStats` the status bar's language segment uses instead of a second, drifting definition of what a language reading is.

### Svelte 5 Runes & Dependency Injection
- **Component State**: Uses modern Svelte 5 runes (`$state`, `$derived`, `$effect`) for local, reactive component state.
- **Store Architecture**: Domain stores (e.g. `repoStore`, `graphStore`, `filterStore`, `harnessStore`) are instantiated using factory functions with injectable dependencies (`createRepoStore(deps)`), enabling 100% headless unit testing without requiring Tauri runtime mocks.
- **Repository Tab Groups**: Multi-repository tab management in `RepoTabBar.svelte` leverages `tabGroups.ts` and `groupState.ts` to manage grouping, tab stacking, and collapsing inactive groups or inactive group tabs while preserving tabs running active shell processes.
- **Domain Modules**: Pure business logic is isolated under `src/lib/` (`files/`, `coverage/`, `health/`, `diff/`, `canvas/`, `terminal/`, `branches/`, `stack/`, `work/`, `github/`, `text/`), completely independent of the DOM. Presentation helpers that still need no DOM of their own live beside them in `ui/`, and the few that genuinely touch elements are quarantined in `dom/`.

### One owner per cross-pane behaviour

Several behaviours are needed by more than one pane, and each was independently
reimplemented at least once before being pulled into a shared module. The rule
is that the pane calls the owner rather than carrying its own copy, and a
contract test holds the panes to it:

| Behaviour | Owner | Enforced by |
|---|---|---|
| Row height for every fixed-row surface | [`src/lib/ui/density.ts`](../src/lib/ui/density.ts) | `density.test.ts` greps each pane for `rowHeight("<surface>", $densityStore)` |
| Tablist roving focus and arrow keys | [`src/lib/dom/tablist.ts`](../src/lib/dom/tablist.ts) | `tablist.test.ts` checks every `role="tablist"` implements what it announces |
| Bounded in-file / in-diff search | [`src/lib/text/lineSearch.ts`](../src/lib/text/lineSearch.ts) | `lineSearch.test.ts` covers the cap, the deadline and the backtracking refusal |
| UI scale | [`src/lib/ui/uiScale.ts`](../src/lib/ui/uiScale.ts) | writes `--ui-font-scale` to `documentElement` |

Two of these are worth stating plainly, because both were live defects:

- **`--ui-font-scale` must be written to the root.** It was previously declared
  on a `<div>` inside `<body>` and read by a rule on `body` — an ancestor of the
  element declaring it. Custom properties inherit *downward only*, so the rule
  resolved the `:root` default of `1` forever and the setting moved nothing.
- **In-file search must go through `lineSearch`.** A hand-rolled `RegExp` loop
  is unbounded: it can spin forever on a zero-width match, and a pattern like
  `(a+)+c` cannot be interrupted once a JavaScript regex starts backtracking.
  The owner refuses such a pattern, caps the match list, and stops at a
  wall-clock deadline — reporting `2 of 5+` rather than presenting a capped
  sample as a total.

### Async Hygiene & Cancellation Guards
When switching between repositories or triggering fast refilters, in-flight IPC calls could return out of order. Waylode guards asynchronous calls using `createAsyncGuard` ([`src/lib/async/guard.ts`](../src/lib/async/guard.ts)). When a repository changes or a new query starts, pending promises from prior invocations are automatically invalidated and dropped.

On the backend, a DevMap live refresh never holds its IPC command on the `devmap status` probe: `start_refresh` waits at most `PROBE_GRACE` (1 s) and otherwise answers with `probe_pending` while the probe finishes in the background. Untracked-file line counting is bounded per refresh by `UntrackedBudget` (2,000 files / 128 MiB, and no single file over 64 MiB); each file is opened `O_NONBLOCK | O_NOFOLLOW`, results are cached against a `ScanIdentity` (length, inode, mtime, ctime), and a row whose lines were not counted carries a warning so its zero is not read as "no lines".

---

## 2. Rust Backend & Subsystems

```mermaid
classDiagram
    class CommandRegistry {
        662 Registered Handlers
        +Checked by scripts/check-ipc-contract.mjs
    }
    class GitEngine {
        +validate_repo()
        +git_text()
        +GitReader
    }
    class GraphSolver {
        +solve_lanes()
        +nogap_bounds()
        +avatar_resolution()
    }
    class Analyzers {
        +detect_languages()
        +scan_coverage()
        +audit_dependencies()
    }
    class StorageAuditor {
        +audit_repository()
        +track_snapshots()
    }
    class GrantsStore {
        +list_grants()
        +revoke_grant()
        +read_policy_override()
    }
    class IngestPipeline {
        +replay_reflog()
        +replay_transcripts()
        +normalize_actor()
    }
    class LedgerStore {
        +append()
        +cursor_tail()
        +query_range()
        +redact_credentials()
    }
    class OpsPlanner {
        +plan_merged_branch_cleanup()
        +review_outgoing_commits()
        +plan_release_publish()
    }
    class MCPServer {
        +discover_tools()
        +snapshot_tools()
        +cache_capabilities()
    }
    class HarnessSidecar {
        +guard_command()
        +guard_file()
        +probe_model()
        +prepare_prompt()
        +settle_reply()
    }
    class WorkbenchStore {
        +cmd_workbench_request()
        +read_profile_briefs()
        +sync_task_records()
    }
    class DevMapSubsystem {
        +devmap_status()
        +devmap_query()
        +devmap_build()
        +preview_blast_radius()
    }

    CommandRegistry --> GitEngine
    CommandRegistry --> GraphSolver
    CommandRegistry --> Analyzers
    CommandRegistry --> StorageAuditor
    CommandRegistry --> OpsPlanner
    CommandRegistry --> HarnessSidecar
    CommandRegistry --> GrantsStore
    CommandRegistry --> IngestPipeline
    CommandRegistry --> LedgerStore
    CommandRegistry --> MCPServer
    CommandRegistry --> WorkbenchStore
    CommandRegistry --> DevMapSubsystem
```

### DevMap Code Intelligence Query Flow

```mermaid
sequenceDiagram
    autonumber
    participant UI as Svelte 5 (Code Map / Suspects / Palette)
    participant IPC as Tauri IPC (cmd_codeintel_*)
    participant Subsystem as src-tauri/src/devmap/
    participant Vendored as Vendored devmap-query (in-process)
    participant Daemon as devmap serve (Socket)
    participant CLI as devmap CLI (Process)

    UI->>IPC: invoke("cmd_codeintel_search", { query, repo_path })
    IPC->>Subsystem: Route to DevMap adapter
    Subsystem->>Subsystem: Check store freshness & schema
    alt In-process store is fresh and ready
        Subsystem->>Vendored: Query local store (.devmap/codeintel/devmap.sqlite)
        Vendored-->>Subsystem: Return symbol / graph results
    else Store is stale or unindexed
        Subsystem->>Daemon: Probe socket for queued indexing
        alt Daemon actively building
            Daemon-->>Subsystem: Return skip_daemon / pending
        else No daemon running
            Subsystem->>CLI: Spawn bounded devmap build --manifest
            CLI-->>Subsystem: Generation committed & manifest written
        end
        Subsystem->>Vendored: Query newly committed store
        Vendored-->>Subsystem: Return symbol / graph results
    end
    Subsystem-->>IPC: CodeintelSearchResponse
    IPC-->>UI: Render interactive graph / suggestions
```

### Subsystem Responsibilities

Finite subprocesses share `engine/process/runner.rs::run_observed`: admission, execution
and Git lock retries consume one command budget. Unix owns nonblocking stdin,
stdout and stderr on the waiting thread; the blocking-platform fallback retains
bounded shared output and keeps its admission permit until every worker exits.
After child exit, output gets one shared two-second EOF grace. Incomplete output
remains distinguishable from complete empty output. Structured-output callers
require complete streams; partial diff and command views retain explicit reasons.
Optional tool installation uses this same runner with cancellation and bounded
progress callbacks. See the [archived subprocess audit](https://github.com/bharathvbcr/GitPulse/blob/16483b7de2b5c74003c7e7af046f7142ece7699b/docs/archive/SUBPROCESS_DIAGNOSTICS_AUDIT.md)
for contracts, regression evidence and platform verification limits.

- **`engine/`**: Git execution sandbox, output parsers, safe diff generation, blame readers, and repository status pollers. Also owns dead-branch evaluation and safe deletion planning (`deadbranch.rs`), DevMap-guided `--cone` sparse worktree provisioning, six-point branch integration verification, orphan process reaping, and ODB-quarantined merge pipelines (`worktree.rs`), copy-on-write worktree cache sync via APFS clonefile / Linux FICLONE (`cow_clone.rs`), lock-serialized `<git-common-dir>/gitpulse/lanes/` multi-agent intent claims, bounded messaging, and read-only three-layer collision radar (`agent_bus.rs`), portless and deterministic worktree route matching (`portless.rs`), and repository-trust-gated lifecycle hooks (`worktree_hooks.rs`). Repeated reads are answered from two caches. `ref_cache.rs` serves ref listings, the config listing and history walks from a file stamp of the ref store, and keeps them in memory only. `churn_store.rs` keeps branch churn across restarts in `churn.v1.sqlite`, under the platform cache directory (`~/Library/Caches/Waylode`, `%LOCALAPPDATA%\Waylode\Cache` or `$XDG_CACHE_HOME/waylode`, migrated from legacy `GitPulse` paths). It measures with the tip's own attributes (`--attr-source=<tip>`) and keys each answer on the diff config, replace refs, `shallow`, `info/grafts`, the attributes files outside the worktree and the git version. The file holds commit ids, counts and 64-bit hashes, never a path. Only the app writes it; deleting it costs recomputation.
- **`graph/`**: Native commit-history lane solver — stable columns by interval allocation, a pinned mainline (the default branch's first-parent chain holds column 0 for the whole window), history simplification for server-side commit filters (a dropped commit hands its lineage to its children, git-style, so a filtered graph stays connected and the mainline re-anchors on the chain's first survivor), parent-child edge layout, and nogap lookback bounds.
- **`asset/`**: What a binary file is, read from its headers: audio, video, images, game assets and packages, textures, fonts, archives and programs. Pure Rust with no Tauri, Git or filesystem access, so the GPUI crates can use it. Every parser reads through a `Source` that bounds the size, the total and the number of reads. `engine/asset_read.rs` opens the files, under the same admission as the text viewer.
- **`analyzer/`**: 
  - `language.rs`: Multi-language classifier (60+ languages), GitHub Linguist color mappings, and fast line-of-code breakdown.
  - `coverage.rs`: Universal coverage artifact scanner (LCOV, Cobertura, Go cover, Istanbul, JaCoCo, Clover), toolchain installer detection, and file-level metrics.
  - `health.rs`: Ecosystem vulnerability checkers (`npm audit`, `cargo-audit`, `pip-audit`, `govulncheck`, `composer audit`, `bundler-audit`, GitHub Dependabot, GitHub Code Scanning), plus supply-chain parsers for `cargo deny` SARIF and `cargo crev` JSONL.
- **`secrets/`**: working-tree secret discovery. The primary scan is `leak_scan::worktree` (the vendored `dc-redact` table, run in-process over every tracked and untracked, non-ignored file, bounded by a per-file cap, a byte budget and a time limit, with every unread input reported as a skip); Kingfisher is the opt-in deep scan (`cmd_scan_secrets` with `deep: true`), which also reads ignored files. `includeHistory: true`, a checkbox beside Rescan, also reads the commits HEAD, the local branches and the tags reach (`leak_scan::history`, within the push scan's bounds; a history read in part makes the scan partial). The report names its `engine`. Each finding crosses IPC as rule ID and name, repo-relative path, line, confidence, its Git location (tracked, history, untracked, ignored, `.git` metadata, nested repository), and a per-scan ordinal grouping rows that hold the same value; values, matched context, Kingfisher fingerprints and redaction hashes never leave Rust. Kingfisher's own audit decides completeness, so a partial scan is never reported clean; scanner stdout is unlogged; a newer scan cancels an older one, so at most one Kingfisher runs.
- **`ai/`**: Structured commit briefs classified from the patch (`commit_brief.rs`: type, scope, subject), loopback LLM completion transport, and optional on-device Apple Intelligence fallback for commit phrasing.
- **`storage/`**: Deep disk-usage auditor (packfiles, loose objects, reflogs, LFS, submodules, caches, oversized files) with time-series history tracking. `storage/hygiene/` owns expiring cleanup previews, activity and filesystem revalidation, exact-entry local removal, and native shared-cache maintenance. The existing policy gate judges every mutation; the Storage UI reuses the inventory and never supplies executable commands. See [Repository hygiene](REPOSITORY_HYGIENE.md) for the contract and platform limits.
- **Global hygiene**: Fleet/Settings invoke the native `storage/hygiene/global.rs` service. Versioned policy, explicit lock release, write-ahead history and cross-process cancellation are shared by the in-app timer and optional macOS headless worker. `devmap-query::hygiene` is the canonical DevCouncil policy; hosts retain mutation and scheduling. See [the hygiene contract](REPOSITORY_HYGIENE.md).
- **`ops.rs`**: Safe, read-only MANVI operation planners for merged branch cleanups, outgoing commit review, and release publishing.
- **`codeintel/`**: In-process DevMap queries against schema-48 stores (`devmap-store` `CURRENT_SCHEMA_VERSION = 48`, `MIN_READER_SCHEMA_VERSION = 48`; `devmap-extract` `EXTRACTION_SCHEMA_VERSION = 159`, `stack_lease_format = 3`, `host_contract_version = 4`, `resolution_reuse_epoch = 51`; `dc-store` `SCHEMA_VERSION = 12`, `WORKBENCH_SCHEMA = 20`) bound to the requested worktree (search, impact, layered impact, neighbors, explore, affected tests, clones, dead symbols) with `walk_incomplete`, rung, and freshness metadata, plus zero-copy linked-worktree graph sharing (`worktree_overlay.rs`: `StackedStore` via `stack_lease.json` pointing to a sealed `0444` `base.sqlite` snapshot + lazy Tree-sitter `delta.sqlite` overlays, read with zero write-on-read, plus CoW/online-backup standalone store seeding with `repo_root` rebinding; a retired `base_store_ref.json` pointer is refused by `refuse_legacy_base_store_ref`, and `overlay.json` and `CasAstStore` sidecars are no longer written). A readable stale snapshot remains navigable; `source_freshness: null` explicitly means a query did not verify the current tree. Status preserves the store's freshness verdict and reason. Failed or degraded freshness checks prevent affected-test selection from being treated as complete. The parser-free embedder cannot certify compiled grammar identity; that limitation is reported, not inferred away. Schema handshake surfaces readable mismatch reasons. See [Zero-copy agentic worktrees](ZERO_COPY_AGENTIC_WORKTREES.md).
- **`devmap/`**: CLI driver for build / refresh / status / preview, repo-map JSON reader, viz payloads, and watcher-gated live refresh (single build per repo). The live-index scheduler retains dirty events during a manual build and retries at the existing one-second minimum spacing, up to 30 retries; exhaustion reports failure. Hidden/inactive repositories retain pending work until eligible, and closed repositories discard it.
- **`markdown/`** + **`syntax/`**: MarkDev's parse model, rendering through MarkDev's `markdev-html` fragment API with reads confined to the repository (`FileAccess::Vault`), opt-in LaTeX to MathML through `pulldown-latex` (`markdown/math.rs`), and tree-sitter highlight spans for the six MarkDev languages. Uses `pulldown-cmark` 0.13.5 (`RUSTSEC-2026-0414`) to prevent exponential event duplication on unclosed/malformed wikilinks (`[[a|]]`) under `ENABLE_WIKILINKS`. The frontend inserts rendered HTML only through `MarkdownContent.svelte`, which namespaces ids and judges every link (`src/lib/files/markdownLinks.ts`).
- **`docs/`**: Repo markdown vault from `git ls-files`, search / broken links / backlinks / doc graph, and link-preserving rename (`git mv` + staged rewrites).
- **`workspace_registry`**: Registers open tabs into DevMap's workspace for cross-repo `::` search.
- **`harness/`**: Sidecar client managing policy gates and local model communication via NDJSON stdio. Before the sidecar is asked, `branch_protection.rs` refuses to delete, rename or move a branch that `.waylode/ci.toml` `[land_queue]` protects or that is locked-in; in a linked worktree the main checkout's file counts as well as the worktree's own. In a bare repository, a submodule or a repository with a separate git directory, only the worktree's own file counts.
- **`hooks/`**: Agent hook bridge, signal guard, and notification intake (`waylode-hook`, legacy alias `gitpulse-hook`). The signal guard models Linux process inspection tools (`procps pkill`/`pgrep`, `psmisc killall`, `sysvinit pidof`) natively on Linux, matching names on `comm` or `argv[0]` basename, reading UIDs from `/proc/<pid>/status` with `kill(2)` permission rules, and escalating unmodelled options to confirmation prompts. The notification client records timed drop records in `<socket>.drops` upon reply deadline expiration, rotated to `.prev` at 32 KiB, tightened to `0600` best-effort, and expired after 7 days using `.prev`'s `ctime`. Hooked `permission_prompt` notifications (and `agy` screen prompt detection via `note_prompt_notice`) raise `agent_prompt`, waking `waylode_terminal_wait` with `matched_reason: "needs_input"`.
- **`agent_mailbox`**: The per-session filesystem mailbox behind **Send to agent** (`<config dir>/agent-mailbox/<claude session uuid>/`): atomic temp+rename publish, one-use claim by atomic rename, bounded size/count/waiters, TTL cleanup, owner and mode and `O_NOFOLLOW` checks. The `waylode-hook deliver` subcommand (a second `Stop` entry with `asyncRewake`) waits on it for a Waylode-launched session and wakes the idle agent with one claimed message; `workbench/send_to_agent.rs` decides the route (mailbox, resume, managed follow-up through Manvi's `work.runs.managed.continue`, or unavailable) and sends only on a confirm of the route that was previewed. See [SECURITY.md](SECURITY.md).
- **`procguard/`**: Child process supervision and Darwin QoS scheduling. On macOS, background-class processes enter Darwin's background band (`PRIO_DARWIN_PROCESS`) in the child process *before* `exec` via a `pre_exec` hook (`procguard::spawn_background`, `ft-b597add5`), ensuring all subsequent forks and execs permanently inherit background scheduling. Spawns fail explicitly with tagged errnos if the band cannot be entered.
- **`terminal/`**: Native PTY lifecycle manager (`portable-pty`) with preserved diagnostics and exit status. Each reader has a 512 KiB output window, released by renderer acknowledgements. Writes lock their own session; Close waits for reaping and capacity release. The frontend lifecycle controller prepares event listeners before spawn, serializes restart and input, and retains failed-close ownership in the global session registry. Under the `waylode-ptyd` host backend (protocol **6**, adding `SpawnRequest.isolation` for runtime isolation postures; protocol **5** added the `screen` notice channel and `Telemetry` prompt fields, with `compat_v4.rs` handling older protocol-4 hosts as read/stop-only until idle), session existence checks (`Host::knows`) evaluate directly from the client-side vouched snapshot, eliminating IPC round-trips to the host daemon. Authority survives spawns, quits, and wrapped exit records mid-adoption, while newly opened connections revoke previous authority. Session exits are recorded strictly once (`record_exit`), and adoption skips already-reported exits while reading `vouched.late` after proxy scans. Listening-port detection (`port_probe.rs`) walks descendants excluding `AGENT_PROCESS_NAMES` and stopping at `SHELL_PROCESS_NAMES` so ports opened by agent shells or child servers are scoped cleanly, and `waylode_terminal_spawn` validates launch flags (`model`, `mode` without `bypass`, and for `claude` repo-relative `settings` files ≤ 64 KiB). Input write timeouts measure idle stalls rather than cumulative totals. Expanding the terminal dock hides and inerts the underlying view to prevent focus leaks. The frontend renderer holds hidden WebGL contexts for up to 5 minutes (`GPU_HIDE_GRACE_MS`, counting toward the 8-context `MAX_VISIBLE_SESSIONS` cap) to eliminate tab-switching lag, recovers from WebGL context loss under a 3-strike budget within 10 minutes, wraps output chunks to guarantee termination outside open DEC 2026 synchronized blocks, supports Unicode 11 double-cell glyphs, and defers fitting on hidden panes (`fitSchedule.ts`). See [Terminal](TERMINAL.md), [Terminal Host](TERMINAL_HOST.md), and the [archived terminal audit](https://github.com/bharathvbcr/GitPulse/blob/16483b7de2b5c74003c7e7af046f7142ece7699b/docs/archive/TERMINAL_AUDIT.md).
- **`mavi/`**: Dedicated Manvi orchestration pane (`cmd_mavi_close_thread_children` closing non-protected child tabs when a thread is forgotten or removed) and structured `AskUserQuestion` confirmation cards (`MaviQuestion.svelte`, sending `QUESTION_DECLINED` + `AGENT_GUIDANCE` so unanswered or declined prompts never count as consent). See [Manvi](MANVI_CHAT.md).
- **`workbench/`**: Task workbench bridge and verification runner. The background verification driver (`workbench-verification`) batches claimed card status queries into a single `latest_many` walk, queries `LIMIT 1` for `work.verify.task` rows, and reuses decision records for parked card notes, reducing background CPU overhead. A second driver, `ci_watch` (`workbench-ci-watch`), carries CI results on an agent's `gitpulse/<task>-<id>` branch to its task: it polls `github::load_workflow_runs_report` only for repositories with a live or just-finished attempt branch, in a bounded budget and only for trusted repositories, and reports each finish to the store with the host-only `signals.record`. What counts as a finish is decided once, in `github/outcome.rs` (`RunOutcome`, the transition detector and one baseline per repository), which the Remote panel's "went red" banner reads too (from its own per-repository cursor over a bounded log of red finishes, so the watcher crossing in-flight to failed first never costs the panel its banner, and the panel's first look announces nothing); a finished run is attributed to an attempt only by the attempt branch GitHub reports it ran on, never by the commit the attempt started from, which is the base branch's own CI; `action_required` is `needs_person`, attention-worthy but never a failure. The notice reaches the OS through the existing notification coordinator; `ci_watch` has no delivery code.
- **`grants/`**: Policy grant model, scoped overrides, and override lifecycle for elevated paths.
- **`ingest/`**: Attribution sources beyond live commands (reflog and transcript replay) that feed durable provenance and audit history. Transcripts are read through a `TranscriptSource` per agent: Claude Code (`~/.claude/projects`, `GITPULSE_TRANSCRIPT_ROOT`, rows with `actor_id` `claude-code`) and Codex (`$CODEX_HOME/sessions`, default `~/.codex/sessions`, `GITPULSE_CODEX_TRANSCRIPT_ROOT` overriding, `actor_id` `codex`; structured tool calls, plus the straight-line literal calls of code-mode `exec` programs read with tree-sitter-javascript under size, time and node bounds; every other code-mode call is counted in `skipped_lines`). Each source is walked under its own depth and file caps; `walk_complete` is true only when every walked source was whole, and a transcript's saved offset is forgotten only after such a walk. A Codex line this build cannot read is counted in `skipped_lines`, never guessed at. Other agents' transcripts are not read.
- **`ledger/`**: WAL-backed action store with redaction, cursors, and bounded replay for history projection.
- **`mcp/`**: MCP 2.0 + Agent Plugins 1.0 server surface, including tool caching and capability discovery. Exposes 118 tools (105 `waylode_*` + 13 `devmap_*`, or 105 with `WAYLODE_MCP_NO_DEVMAP=1`), 4 prompts, and 17 `waylode://` resources (15 facets, a manifest and a health document). Read tools (`readOnlyHint: true`, including `waylode_worktree_inbox` and `waylode_worktree_radar`) never mutate Git or task state; writes are restricted to the repository-trust-gated task-board tools and `waylode_worktree_*` lifecycle/coordination tools (legacy `gitpulse_*` aliases also resolve; `WAYLODE_MCP_EXPOSE_LEGACY=1` advertises them), with Git mutations gated through `harness::guard_command` (`src-tauri/src/mcp/mod.rs`).
- **`sysload/`**: The host-load sensor. A sampler in the app process only reads memory pressure, swap, compressor counters, load, open files, disk, thermal state and power every 2 s, scans the process table for agent sessions (by executable, launched vs observed through `WAYLODE_RUN_ID` / `WAYLODE_SESSION_ID` with `GITPULSE_*` fallbacks), launched-tree footprints and disk-write rates, memguard and foreign orphans, and publishes `host-load.v1`: a fixed-size sequence-locked record in the per-user config directory that any Waylode process reads without asking the app. It measures and publishes only; admission, shedding and leases consume it. See [Load governor](LOAD_GOVERNOR.md).
- **`logging.rs`**: Diagnostics for the backend. A 1,000-entry in-memory ring behind the `log` facade, a panic hook that records the payload, the location and a bounded backtrace, and a durable append-only mirror under the platform log directory (`~/Library/Logs/Waylode` on macOS, `%LOCALAPPDATA%\\Waylode\\logs` on Windows, `$XDG_STATE_HOME/waylode` otherwise; `WAYLODE_LOG_DIR` and legacy `GITPULSE_LOG_DIR` override all three). See [Diagnostics](#5-diagnostics) below.
- **`isolation/`**: Runtime isolation policy and backends (`Native`, `Contained`, `Container`) across provider sandboxes, OS sandboxes (`sandbox-exec` / `bwrap` / `landlock`), ephemeral OCI containers / Apple microVMs, egress proxy/bridge, Git boundary/guard, and signing broker.
- **`enterprise_policy/`, `enterprise_install/`, `enterprise_console/`, `enterprise_status.rs` & `cli/`**: Managed organization `policy.json` enforcement, locked settings, isolation floor, browser-based policy console, and the headless `wl` CLI (`status`, `doctor`, `open`, `worktree`, `daemon`, `best-of-n`, `conflict`, `proposals`, `workspace`, `pr`, `provenance`, `landed`, `a2a`, `policy install|status|check|console`, `update check|apply`). See [Organization policy](ORGANIZATION_POLICY.md).
- **`browser/`**: Isolated `wry` webview pane without Tauri IPC bridge, local dev-server discovery, and URL policy enforcement (macOS).
- **`firebase/`**: Firebase CLI integration for App Hosting backends, rollouts, and diagnostics.
- **`campaigns/`**: Multi-node DAG campaign supervisor, naming, and replay bundles.
- **`build_cache.rs`**: Two-stage Blake3 + `.d` dep-info / `# env-dep:` content-addressed compiler cache backing `waylode-rustc`.
- **`updates/`**: Facade over `desktop/updater`, which owns the update checks against signed channel manifests, the verified download and staging, and the atomic swap with automatic rollback. Automatic checks are off by default.
- **`vscode_ext/`**: Reads declarative VS Code extensions, which never run code.
- **`crates/waylode-worktree/`**: Standalone workspace member building `waylode-worktree` (worktree orchestrator, DevMap delta overlay compiler, and `<git-common-dir>/gitpulse/lanes/` multi-agent coordination CLI) and `waylode-rustc`. `src-tauri/Cargo.toml` also builds `waylode-rustc` from `src-tauri/src/bin/waylode-rustc.rs`, sharing the `build_cache` module. See [Zero-copy agentic worktrees](ZERO_COPY_AGENTIC_WORKTREES.md).

### Workspace crates, binaries, and companion surfaces

| Location | Contents |
| --- | --- |
| `src-tauri/Cargo.toml` (7 binaries) | `waylode` (GUI, `gui` feature), `wl` (headless CLI), `wayloded` (attribution daemon), `waylode-mcp` (MCP stdio server), `waylode-hook` (agent hook dispatcher), `waylode-ptyd` (Unix PTY host, protocol 6), `waylode-rustc` (`RUSTC_WRAPPER` cache) |
| `src-tauri/crates/` (4 internal headless crates) | `waylode-core-lib` (extension traits), `waylode-explorer` (headless file-explorer core), `waylode-protocol` (Noise IK E2EE tunnel, P-256 verification, a UniFFI-ready API), `waylode-vt` (terminal state core wrapping `alacritty_terminal`) |
| `crates/` (7 top-level crates) | `waylode-cred-broker` (per-VM ephemeral credential broker), `waylode-gate-proxy` (remote fail-closed verdict relay), `waylode-term` (4-crate standalone terminal engine workspace: `core`, `glyphs`, `vt`, `wasm`), `waylode-worktree` (worktree orchestrator & `waylode-rustc`), and 3 isolated GPUI prototypes (`waylode-gpui-shell`, `waylode-gpui-term`, `waylode-gpui-views` behind the `gpui-views` feature gate) |
| `src-tauri/vendored/` (20 vendored crates) | DevCouncil `dc-*` (10: `dc-evidence`, `dc-glob`, `dc-grep`, `dc-lappi`, `dc-parse-repair`, `dc-proc`, `dc-redact`, `dc-regress`, `dc-regress-store`, `dc-store`), DevCouncil `devmap-*` (5: `devmap-analyze`, `devmap-extract`, `devmap-query`, `devmap-resolve`, `devmap-store`), `mcp-negotiation` (1), and MarkDev `markdev-*` (4: `markdev-highlight`, `markdev-html`, `markdev-md`, `markdev-vault`) — manifest tracked in `VENDOR.json` |
| `src-tauri/framework/` (8 patched crates) | `libappindicator-sys`, `muda`, `notify`, `tao`, `tauri`, `tauri-runtime`, `tauri-runtime-wry`, `wry` (local fixes tracked in `PATCHES.json`) |
| `apps/mobile/` | Expo SDK 58 / React Native 0.88 iOS + Android companion app sharing the wire format of `src-tauri/crates/waylode-protocol`; the native binding and pairing are not shipped yet |
| `go/` | Go 1.27 (`go 1.27.0`, `toolchain go1.27.5`) hosting `go/cmd/gusset-check` (`bun run gusset:check`) |
| `plugins/waylode/` | Unified agent plugin manifests (Claude Code, Codex, Cursor, Antigravity), hooks, and 12 skills |

### Worktree binding authority

A worktree's task binding is a ledger event (`worktree.bind` / `worktree.unbind`), and the gate derives task-scope authority from it, so who may write one is a security boundary.

- **Who may write.** Only the Waylode app and the bind/unbind commands (`ledger::bindings::bind`, `unbind` and their `_with` forms), writing the **anchor** ledger (the primary checkout's `.devcouncil/ledger.sqlite`), may set a binding. A row written any other way (a process in a linked worktree writing its own ledger, a hand-edited database) is not a binding.
- **Precedence is insertion order, for the gate and for history alike.** Within a ledger the newest bind or unbind is the row with the highest `id`, which `write_tx` (`BEGIN IMMEDIATE`) serialises across processes. `ts_utc` is display data: a backward clock step or a future-dated row cannot make an older bind beat a later unbind or rebind. `binding_order!()` is the one definition, used by `latest_binding`, `newest_binding_readonly`, `binding_as_of` and `BindingHistory`, so ingest attribution cannot name a task the gate would not have enforced. "Held at a moment" is the row inserted last among those stamped at or before it. A bind or unbind stamped more than `FAR_FUTURE_TOLERANCE_MS` (24 h) ahead of the clock is logged as `dated in the future`.
- **Sibling ledgers: the initial pass is grandfathered (B+).** Older builds wrote a binding into the worktree's own ledger. A sibling enumerated before the anchor's initial consolidation pass completed is legacy: the rows it held then keep setting bindings, so an upgrade never turns a bound worktree unbound. That is decided once per sibling and stored in its `ledger_family_imports` row as `legacy@<max id>|<path>`, so a pass that is cut short and resumed keeps legacy authority for the rows up to that bound however many runs it takes; rows past the bound, and every row of a sibling first seen after the pass, are history only. Rows from different legacy siblings are ranked by `(ts_utc, ulid)`, the one cross-database key (row ids mean nothing across databases); a far-future date ranks below every believable one. The pass itself is one `family-initial-pass` row in the same table (no schema change): cursor 0 while unfinished, 1 once it ended. No row means no pass has finished, whatever source rows an older build left, so an upgrade from a build that kept no marker treats every sibling still present as legacy. A fresh family closes its window when a bind or unbind creates the ledger (nothing legacy can exist), and a read-only caller never writes the marker. Everything after the pass is imported as `worktree.bind.imported` / `worktree.unbind.imported`: visible in history, matched by no binding read, however it is dated. File timestamps play no part: the same user can rewrite them. Residuals, not closed: a ledger created by a plain append (hook, ingest) rather than a bind has no marker until the first consolidation, and a sibling ledger that appears in that gap counts as legacy; deleting the marker row, or resetting it to 0, reopens the initial pass, which takes a write to the anchor itself.
- **Demotions are never silent.** An import that demotes rows logs how many and from which sibling. The running count is its own field, `history_only_bindings`, on `LedgerStatus` (the app status and every MCP surface: the status, insights and ledger tools and resources, and their output schema), so it coexists with any `error_code`. The status also carries it as `error_code` `binding_rows_history_only`, with the count in the message, when the slot is free or holds only the legacy-unconsolidated caveat; a real failure keeps the slot there. Rebind the worktree in Waylode if one was meant.
- **What this does not claim.** The ledger is not tamper-evident against a same-user writer of the anchor itself: it is a file inside the checkout and carries no signature or hash chain, so whoever can write the anchor ledger directly can write any row, including a bind. This narrows what a sibling worktree can contribute; it does not authenticate the anchor.

---

### Agent Git operation log security boundary

On macOS, each git command that writes and that Claude Code's gate allows asks
the app for a pre-operation snapshot, best effort, stored under
`refs/gitpulse/ops/<n>` (`src-tauri/src/engine/git_writer.rs`), exposing a
new ref-write surface whose authority and hygiene rules are bounded as follows:

- **App-only ref authority (`hooks/` stays decide-only).** Only the Waylode
  desktop app process inside `GitWriter::record_op_snapshot` (serialized under
  `repo_mutation_lock`) writes or prunes `refs/gitpulse/ops/*`.
  `src-tauri/src/hooks/` never runs `update-ref`, `commit-tree`, or `GitWriter`
  directly; it only sends `Request::RecordGitOp` over the UID-authenticated
  single-instance Unix socket mailbox (`src-tauri/src/desktop/instance.rs`).
- **Fail-visible degradation, never silent gaps.** When the app mailbox is
  unreachable or snapshot creation fails, `hooks/` appends an `"unsnapshotted"`
  row via `ledger::record_unsnapshotted_git_op` and attaches a visible
  `HookOutput` warning rather than failing open silently.
- **Secret redaction before object creation.** Command text embedded in
  snapshot commit metadata passes through `crate::ledger::redact::text` prior to
  `git commit-tree` so tokens or credentials in shell text do not enter the
  object database.
- **Guarded CAS restore and dirty-worktree gate.** `cmd_undo_op_snapshot` runs
  under `harness::guard`, refuses parked multi-step repository states
  (`repo_op::detect`), refuses dirty working trees unless `confirm_dirty` is
  explicitly checked after UI review in `ReflogViewer.svelte`, restores recorded
  refs atomically with `git update-ref --stdin -z` against explicit expected
  old OIDs (refusing and naming any ref that moved since review), and logs a
  `git.op.undo` row carrying `before_ref` and `after_ref`.
- **One-click Undo names one operation and asks about the rest.** An app
  operation that is done rewrites its snapshot with where it left the branches
  and tags (`GitWriter::finish_op_snapshot`), and its command answers with the
  snapshot's number. The toast undoes that number or nothing. Refs that changed
  after the operation (`LatestOpSnapshot::changed_since`) are listed and
  confirmed, and the undo refuses when the list is another one by then. An undo
  never applies an operation again; only Redo uses the snapshot an undo takes.
- **No repository config writes.** `git commit-tree` uses inline `-c` author,
  email, and `commit.gpgsign=false` flags only; retention pruning
  (`MAX_OPS = 50` oldest eviction and seven-day expiry) deletes refs solely via
  `git update-ref -d` without writing `.git/config`.

---

### Core Git mutation contracts (1.0.0)

`repoStore` captures the originating repository and selection. Bulk staging
uses `cmd_change_index` and `GitWriter::change_index_with`, which validates literal
paths, holds the shared repository mutation lock, judges every command plan,
and executes the same argv. Requests are limited to 20,000 paths, 4 MiB of path
bytes and 4,096 bytes per path; chunks contain at most 128 paths and a 12 KiB
argument estimate. All policy checks precede writes. A later Git failure names
the completed prefix, and the frontend refreshes under the same activity owner.
This is bounded sequential execution, not rollback across chunks.

`FileStatus` remains one record per path for repository totals. Its two
porcelain columns are independent. Native status includes staged and unstaged
churn separately; `fileStatus.ts` projects either side for sidebar/diff rows,
filters, staging, explorer actions and native menu availability. Status polling
compares each side's counts so redistributing edits across the index refreshes
views even when aggregate churn stays the same.

Selected-file commits use Git's `--only` and NUL-delimited literal pathspecs so
unrelated staged work stays in the index. Path-limited unstaging changes only the
index and supports unborn branches. The UI expands staged renames to both paths.

Clone attempts allocate a private sibling directory. `fs_entry` owns atomic
publication without replacement, shared with conflict recovery. Unix conflict
recovery retains its pinned parent descriptors; Windows retains its pinned
ancestors and verbatim path conversion. macOS and Linux use exclusive rename
syscalls; Windows uses `MoveFileExW` without replacement. Unsupported platforms
or filesystems return an error. Cleanup removes only the calling attempt's
staging directory, with retained paths reported when cleanup fails.

The stash list returns `{ entries, truncated }` with a 500-entry/2 MiB cap.
Previews return `DiffPayload` with an 8 MiB cap and truncation reason. The UI
validates listing records, keys entries by position plus OID, guards async
previews against repository changes, and uses the existing read-only CodeViewer.
Stash creation defaults to including untracked files and not keeping the index;
explicit options are shared by policy evaluation and Git execution.

Clearing the list first saves it under one ref below `refs/gitpulse/stash-backup/`
(`engine/stash_clear.rs`): a chain of commits, one for each stash, that holds the
stashes themselves. Nothing is cleared unless that chain reads back as the list.
Waylode never deletes such a ref. A mirror push includes it, as it does every ref.

## 3. High-Performance Commit Graph Renderer

The commit graph utilizes a GPU-accelerated HTML5 Canvas with custom paint scheduling:

```mermaid
sequenceDiagram
    participant Git as Rust GitReader
    participant Solver as Rust Graph Solver
    participant Store as Svelte GraphStore
    participant Canvas as Canvas GraphRenderer
    participant GPU as WebGL/Canvas2D Context

    Git->>Solver: Raw commit log & parents
    Solver->>Solver: Pin the default branch to column 0, solve stable lanes
    Solver->>Store: Structured GraphPayload (commits, lanes, refs)
    Store->>Canvas: Virtual window viewport (visible rows + buffer)
    Canvas->>GPU: Draw curved branch lanes & rail connectors
    Canvas->>GPU: Render commit nodes & author avatars
    Canvas->>GPU: Paint branch/tag ref badges
```

- **Ref scope — the walk and the labels are one decision** (`graph/ref_scope.rs`): the history walk and the decoration listing are derived from a single list, so the graph cannot open a lane it has no name for. `RefScope::Named` (the default) walks `HEAD --branches --remotes --tags` and labels `refs/heads`, `refs/remotes`, `refs/tags`; `RefScope::All` walks git's `--all` and labels everything under `refs/` as `RefKind::Other`. `--all` used to be hard-coded on the walk side alone, so machine-written namespaces (agent turn checkpoints, `refs/prefetch/*`, CI `refs/pull/*`) opened anonymous lanes — on one real repository, 18 such refs took 65 commits of straight history to 101 rows and 35 lanes. Whatever a named walk leaves out is counted and named in the payload's `warnings` (`probe_hidden_history`), because history that is not drawn must not look like history that does not exist — and the count is of hidden COMMITS, not hidden refs, since a `refs/archive/*` pointing at an ancestor of `main` is drawn and hides nothing. The same named set feeds the Pulse report, so contributor and churn metrics measure people rather than tooling. Two rules are load-bearing and each has a test that fails without it: the named set matches on PATH COMPONENTS (`refs/headsfoo/x` is not a branch, and `tests/graph_ref_scope_stress.rs` checks the classifier against git itself rather than against our belief about git), and the walk carries `--ignore-missing` because naming `HEAD` otherwise fails outright on an unborn HEAD — a fresh repository or any `git checkout --orphan` branch. Decoration lists are capped per kind (`REFS_TAG_CAP`, `REFS_OTHER_CAP`) and a `RefListing` reports how many were dropped, so a CI mirror's six figures of `refs/pull/*` can neither reach the IPC payload nor pass for a complete label set.
- **Topological Lane Solver**: Runs natively in Rust (`graph/lane_solver.rs`), single-threaded — one linear pass over the `--topo-order` walk. History is decomposed into first-parent segments, each holding one column for its whole lifetime (in-flight connectors included) by greedy interval allocation, so the graph is exactly as wide as its peak concurrent occupancy.
- **Pinned mainline**: The default branch's first-parent chain (`resolve_mainline_hint` in `commands/commit_graph.rs`: the repository's default branch, local tip first, extended through a remote-tracking copy that is ahead; HEAD as the fallback; the newest commit otherwise) is reserved before any row is walked and pinned to column 0 in palette colour 0 for the entire window. Feature chains close INTO that column and can never claim a main ancestor first, so `main` is one straight rail however the walk interleaved merged branches with it; at a window cut the rail ends with a stub rather than continuing into a merged-in branch. Rows carry `is_mainline`, the payload carries `mainline_id`/`mainline_name`, and the graph tooltip names the rail.
- **Async runtime**: `rayon` and `tokio` are the direct concurrency dependencies in `src-tauri/Cargo.toml`. `tokio` is pinned with an exact `=` requirement to the version `Cargo.lock` already resolves for Tauri, so declaring it adds no package, and it is used for two things only: `pools.rs` builds the runtime Tauri runs on (2 to 4 async workers, at most 64 blocking threads) and hands it over with `tauri::async_runtime::set` as the first call in `run()`, and `commands/mod.rs` bounds background commands with a two-permit `tokio::sync::Semaphore`. Rayon's global pool is sized to half the logical cores, rounded up. Blocking work leaves the IPC thread through `tauri::async_runtime::spawn_blocking` (see `off_thread` in `commands/mod.rs`).
- **Nogap Lookback Bounds**: Prevents disconnected lane lines across virtualized scrolling regions.
- **Author Avatars**: Fast on-canvas rendering with caching for author initials, identicons, and GitHub avatars.
- **Frame Scheduling**: Draws in requestAnimationFrame batches, avoiding UI thrashing during rapid kinetic scrolling. No frame-rate figure is claimed; the measured lane-solve and window-assembly timings are in [PERFORMANCE.md](PERFORMANCE.md).

---

## 4. Strict IPC & Type Contracts

Waylode enforces compile-time and pre-commit contract safety across the Rust/TypeScript boundary:

| Contract Tool | Command | Description |
| --- | --- | --- |
| **IPC Checker** | `bun run check:ipc` | Verifies all 662 Rust `cmd_*` handlers match frontend `invoke()` calls with zero untracked orphans. |
| **Type Sync Checker** | `bun run check:types` | Asserts Rust Serde structs match TypeScript interfaces field-for-field and wire-type-for-wire-type across 4834 data fields, over 696 structs, in 251 contracts. The IPC payload types that remain unchecked are enumerated with a reason each in `scripts/ipc-type-coverage-contract.test.ts`. |
| **Release Version Gate** | `bun run check:release` | Validates that `package.json`, `tauri.conf.json`, `Cargo.toml`, `Cargo.lock`, and every discovered plugin manifest agree. Plugin manifests are found under `plugins/<name>/` rather than hardcoded, because one package ships a manifest per agent client and the newest one is the likeliest to be missed. |
| **MCP Install Doctor** | `bun run mcp:doctor` | Handshakes the `waylode-mcp` (or legacy `gitpulse-mcp`) on PATH — the binary the plugin manifests spawn — and asserts both its version and its manifest's store schema match this tree, then asks what source both binaries were built from against the digest `mcp:install` (a source-checkout command) recorded. Version is the release identity and cannot see a fix that landed between releases; the digest can. Missing schema identity is unresponsive, never a pass, and an unrecorded install is *unverifiable*, never an OK. Reports *absent*, *unresponsive*, *stale*, and *unverifiable* as distinct failures. |

### Typed Command Errors across IPC

Command runners propagate failures through the `CommandError` enum directly to the command edge (`refactor/typed-command-error`). This eliminates the legacy thread-local error store (`take_last_error`), guaranteeing that errors are structured, typed, and cannot leak between concurrent command invocations or worker threads across the Tauri IPC seam. Errors serialize across IPC with their error kind intact, allowing frontend invoke callers to distinguish specific failure domains (e.g. git bounds, locks, or permission gates) from generic transport failures.

---

## 5. Diagnostics

Diagnostics capture reported errors and performance observations on both
sides of IPC. Frontend entries persist in localStorage; backend entries mirror
to a bounded log file. Neither is a complete profiler or proof that an
unreported operation was healthy.

| | Frontend | Backend |
| --- | --- | --- |
| Owner | `src/lib/diagnostics/` | `src-tauri/src/logging.rs` |
| Captures | uncaught errors, unhandled rejections, `console.error/warn`, `<svelte:boundary>` pane crashes, panel catches via `reportPanelError`, visible-window event-loop delays | `log::*` calls, slow commands through `off_thread`, and the panic hook (payload, location, bounded backtrace) |
| In memory | 500-entry ring, coalesced by fingerprint | 1,000-entry ring |
| Survives a crash | when `localStorage` is writable; failed saves are visible | when the durable mirror is writable; degradation is reported |
| Read back by | the Diagnostics panel | `cmd_diagnostic_log_tail` (this session) and `cmd_diagnostic_persisted_log` (durable, spans sessions) |

Each of the six logging binaries built from `src-tauri` — `waylode`, `wl`, `wayloded`, `waylode-mcp`, `waylode-hook`, and `waylode-ptyd` (with legacy `gitpulse*` alias support where documented; `waylode-rustc` is the compiler-cache wrapper and does not call `logging::init()`) —
installs the logger and the panic hook and writes its own log file. The file is
appended rather than truncated at startup, so the lines above a session marker
are the previous run's: after a crash and a relaunch, the reason is still there
to read. It rotates into a dated archive (`<binary>.<UTC time>.log`) at 2 MiB and when
the UTC day changes. The app and the daemon delete archives older than seven
days at startup and daily, and keep the directory under a 128 MiB cap
(`logging/retention.rs`); `cmd_diagnostic_log_files` reports what is kept and
whether the cap cut the record short. `WAYLODE_LOG_LEVEL` sets the starting
level for every binary, and `cmd_diagnostic_set_detailed` raises it to debug
until the app restarts.

Three properties are deliberate and are pinned by
`scripts/diagnostics-contract.test.ts`:

1. **The panic hook is installed after `logging::init()`, never before.** It
   captures its logger at install time, so an early install binds nothing and
   every later panic is recorded where no one can read it — a hook that looks
   installed and is inert.
2. **Nothing on the sink's write path can panic.** A panic raised while a panic
   is being handled aborts the process immediately, destroying the evidence at
   the one moment it matters. Write failures are recorded, not raised.
3. **A log that could not be written never looks like a quiet one.**
   `PersistedLog` carries `path` and `degraded` beside its lines, and the copied
   report always writes the section — so "nothing went wrong", "nothing could be
   recorded" and "this build keeps no log" stay three distinct answers.

There is no remote crash reporting, by design: nothing here leaves the machine.
The Diagnostics panel copies the whole report to the clipboard and the user
decides where it goes.

The frontend exposes storage readiness, successful saves, memory-only failures,
incomplete restored history, and the count of suppressed development reload
messages. A failed write suspends automatic retries until **Retry saving**;
the in-memory ring continues recording. Production module-load, WebView, and
ResizeObserver errors are retained. Saved duplicate IDs are repaired before
rendering; invalid calendar dates are rejected with an incomplete-history note.

Entries carry both the app version and a unique bundle ID, so consecutive
errors from different builds never coalesce. Pane crashes snapshot navigation,
stack head/tail, and the visible Code subpane's bounded request IDs before a
deferred store write. `bun run build` saves matching chunks, SHA-256 hashes,
and source maps under `.build-evidence/<build-id>/`; source maps are removed
from `dist/`. This directory is ignored and stays local. The distributable
`build-info.json` contains only build ID, version, time, Git revision, and
dirty-state metadata. Retain the matching evidence directory for any build
being diagnosed; no remote source-map upload is configured.
Retention runs only after a build has written every output file, so a failed
build prunes nothing. It keeps the three newest dirty (dev) snapshots younger
than 14 days, every clean snapshot whose revision a tag points at (any tag,
including `safety/…-before-retag`), and the five newest other clean ones. A
snapshot whose manifest is unreadable or does not name its own directory is
never pruned, nor is any clean one while tags cannot be listed
(`pruneEvidence` in `scripts/build-evidence.mjs`).

`bun run test:browser` and the macOS `bun run test:webkit` mount the actual
Code components and Diagnostics window with explicit IPC fixtures. Both
require the duplicate-key crash canary and every assertion to complete.

### Performance observations

`logging/performance.rs` observes the existing `off_thread` command boundary:
commands taking at least one second produce `[performance]` warnings with a
compiler-provided operation label, outcome, blocking-pool queue time, and work
time. The label is diagnostic text, not a stable command identifier. No
arguments, result bodies, or error payloads enter these records. Each label
reports at most once per 30 seconds; subsequent reports include accumulated
slow-call counts and separate queue/work maxima. State holds at most 256
labels plus an explicitly grouped overflow bucket. Fast commands take clock
readings without acquiring the timing-state mutex. Commands that never finish
cannot emit a completion timing; existing panic logging remains independent.

`diagnostics/responsiveness.ts` samples the visible, focused UI every 500 ms and
records timer lateness of at least 250 ms under `performance:ui`. It stops
while the document is hidden or the window is unfocused, drops unreported
samples on the way out, rebases on return, and aggregates repeated observations
into at most one report per 30 seconds. Gaps of 30 seconds or more are labelled
as possibly including system sleep or suspension. Restore also folds consecutive
observations that differ only in sample counts, so a blob written before that
masking does not reopen as dozens of distinct warnings. This detects scheduling
delays, not frame rate or root cause, and does not cover every short stall.

`async/pacedQueue.ts` owns bounded background scheduling for document and
code-index refreshes. Each service admits one scan across the workspace, with
a one-second pause after completion. Its 200 ms debounce has a one-second
maximum wait before a request becomes eligible; queue and active-scan time can
add further delay. A change during a rebuild retains one follow-up. Each queue
holds 64 repository paths and reports overflow through Diagnostics. Reset
cancels pending work without pretending an issued native command has stopped;
old code-index outcomes cannot repopulate reset state. Index status retention
is capped at 65 entries. Explicit document queries and native callers do not
pass through this background scheduling gate.

`async/backgroundScope.ts` connects the queues to the open repository tabs,
active repository and document visibility. Hidden and inactive repositories
retain coalesced dirty work without scheduling polling timers. Closing a tab
forgets its pending work and invalidates any old index publication; reopening
cannot revive that old result. Activation gives rendering a 200 ms grace
period, and the normal completion cooldown still applies. Explicit queries
remain available immediately. This scope applies to the docs/index queues;
repository state and metrics retain their own refresh policies.

The native document cache retains eight vaults, evicting the least recently used entry.
Queries hold an immutable vault snapshot after releasing the cache mutexes, so graph
layout and search do not block cache access for other repositories. Concurrent cold loads share a slot per resident repository;
invalidation detaches the slot, so an older build cannot restore stale cached
state. A vault
admits at most 5,000 files and 32 MiB of source text; metadata and actual reads
are both bounded, and the existing `truncated` field reports a resource cap.
Reads require regular files within the repository. These are input/retention
bounds, not a hard process-RSS ceiling; parsed indexes and active readers add
memory.

Refresh rereads admitted source bytes and borrows previously parsed notes
whose path and exact text match. An unchanged note set and scan status reuse
the entire indexed snapshot. Changed notes are parsed and link/search indexes
are rebuilt; size and modification time alone never establish freshness.
The Git pathspecs use the parser's canonical extension list with case-insensitive
matching, retaining tracked-file authority for all supported Markdown variants.

Git commands resolve their executable against the child's extended PATH on
Unix to preserve Rust's `posix_spawn` fast path on macOS. Relative PATH entries
retain OS resolution semantics and the fork fallback. The subprocess deadline
includes admission to the process gate and child runtime. Pipe settlement has
an additional bounded grace period. Unix stdin writers use nonblocking writes
and readiness polling, allowing cancellation without throttling input with a
fixed sleep. On other platforms the caller still bounds its wait, but a
blocked OS write may outlive that caller until the pipe closes.

Automatic indexing and watcher-triggered document refresh carry a synchronous
background-process scope. Background children may hold at most a quarter of
the global slots (at least one); a waiting background class reserves the next
available slot when none is running. This leaves interactive capacity while
allowing indexing to progress under foreground traffic. Timeout and panic
cleanup release both counts and reservations. Priority is restored before a
blocking worker is reused, and is not inherited by unrelated new threads.
Explicit document refresh defaults to foreground priority through the optional
`background` IPC argument. This is application admission priority, not an OS
QoS assignment.

See [Performance diagnostics](PERFORMANCE.md) for capture instructions and
verification limits.

## Agentic workbench (implemented core; broader qualification in progress)

`TaskBoard.svelte` presents global, persistent-workspace and repository scopes over
one profile task store. `src/lib/workbench/client.ts` validates responses and sends
typed operations through `cmd_workbench_request`. The native adapter bounds request
admission and runs storage off the UI thread. Manvi's vendored `dc-store` owns all
schemas, row transactions, revisions, receipts, membership and proposal lifecycle;
these profile records are separate from repository execution tasks and leases.
The user-facing workflow is documented in [Tasks and workspaces](TASKS_AND_WORKSPACES.md).

`TaskBoard` reuses this client for board/list layouts, selection, context actions,
status/priority edits and deletion. Full-text search goes to the store;
`taskOrganize.ts` applies facets to loaded pages, so filtered cards and selection
are not a complete-profile query. `taskMenu.ts` derives actions from selection.
`taskDelete.ts` serializes at most 50 deletions, with per-attempt deadlines and
stable request IDs for retries inside a pass; failed and skipped records remain
visible. Bulk edits report per-task failures and are not an all-or-nothing transaction.

`TaskEditor` and `TaskManviAssist` seed title/description from notes, save before
requesting a proposal, and accept changes against task/proposal revisions.
`QuickEnhanceSheet` presents the existing task details and proposal lifecycle
without adding a storage or provider endpoint. Field locks exclude title and/or
description from enhancement. Generation, acceptance and dismissal remain
separate operations owned by Manvi.

Apple Intelligence is a second engine for that same lifecycle, not a second
lifecycle. `src-tauri/swift/AppleIntelligence.swift` is the whole Swift side:
three C entry points over Apple's Foundation Models framework, compiled by
`build.rs` only when the selected macOS SDK actually contains
`FoundationModels.framework`, and linked behind the `apple_intelligence` cfg.
`ai/apple.rs` bounds and validates a request before any model runs, and keeps
three negatives apart that a single boolean would merge: **not compiled in**
(a fact about the build), **unsupported OS** (this Mac is below macOS 26), and
**unavailable** with the framework's own reason (Apple Intelligence switched
off, device not eligible, model not ready). `cmd_apple_intelligence_status` is
infallible for the same reason — every "no" is a state a reader may be able to
act on.

`runAppleEnhancement` in `taskEnhance.ts` creates the proposal in the local
store exactly as Manvi does, runs the model on this thread instead of routing
`enhancements.generate` to the sidecar, then publishes the result with
`enhancements.complete`. The proposal keeps its id, revision, source revision
and history, so acceptance, undo, dismissal, the suggestion picker and field locks
never learn which engine wrote the text. A generation that fails is written
back as a failed proposal before the error is rethrown: a `pending` record
holds the store's one-live-attempt lock for its whole 180-second lease. Nothing
in a request reaches a socket — no model selection travels with it, and the
`GITPULSE_DISABLE_APPLE_INTELLIGENCE=1` build reports "not compiled in" rather
than claiming anything about the reader's Mac.

`taskCompose.ts` formats new, unsaved drafts with an explicit draft label. Saved
tasks always copy `items.brief.get` at their saved revision; unsaved editor changes
are excluded and named. Board copying attempts at most eight saved tasks and
reports partial results. Neither copy path launches a process.

`items.brief.get` generates the canonical task export inside the store's read
transaction. It requires the editor's saved revision and includes the exact task
plus all ordered repository references and the home workspace, each with a
revision. Copying no longer depends on the frontend's paginated repository list.
The operation omits repository identities/remotes, refuses stale or incomplete
snapshots, and starts no model worker. The export opens with an `## Agent guidance`
section (dc-store `AGENT_GUIDANCE`: read the repository and its code before
writing, Waylode / DevMap / DevCouncil, the engineering and verification rules),
so every lane that delivers it, from a clipboard copy to a terminal launch to a
managed run, tells the agent the same thing and the run snapshot records it.
Lanes add only what they alone know (the completion rule for the permission mode),
and the `tasks/` brief reader skips the section on import.

Schema-five run records retain one immutable brief per attempt, bounded active
reservations, and a one-use launch claim. A reservation belongs to a checkout
(its `git_dir`), not to the repository: agents in separate worktrees of one
repository run concurrently, a second attempt in the same working tree is
refused as `checkout_busy`, and the profile holds at most the user's limit of live attempts (`agent_launch.max_live_runs` in `tools.json`, 1–64, default 8; a block of its own because v1.3.5 reads `agent_defaults` with `deny_unknown_fields`), which the host passes to the store as `runs.prepare`'s `max_active_runs` on every preparation. Raw `runs.prepare` is host-only. Managed launches are exclusive per attempt (`managed_launches`), not per host. `workbench/terminal_launch.rs` adds
native `runs.prepare_terminal` through existing workbench IPC, observing actual
cwd, Git directories, commit and branch before preparation. Native `runs.claim`
rechecks those observations and then delegates snapshot/CAS validation to Manvi.
An exact claim replay returns `claim_consumed`; process exit never accepts a task.
The agent moves its own task instead: `waylode_complete_task` (MCP,
`workbench/intake.rs::complete_task`) changes only the status to in progress,
review or done, appends the agent's summary to the task logs, honours an
`expected_revision`, never reopens a done task, and resolves the task through
the same trusted-repository gate as the other task tools.
`waylode_delete_task` (`intake.rs::delete_task`) and `waylode_merge_tasks`
(`intake_merge.rs::merge_tasks`) are the destructive task tools. Both remove a
card through `intake.rs::record_and_delete`: the required reason is appended to
the task's logs with `items.put`, then the store's own `items.delete` — the soft
delete the board performs — runs at exactly the revision that write produced,
so the deleted revision carries the reason. That is two store writes, because
`items.delete` takes no payload; a change between them leaves the task live
and nothing deleted. A task already deleted is found through `items.history`
(which, unlike `items.get`, still sees it) and answered `unchanged`; a task
linked to other repositories is refused as `shared_task`, and one with a live
agent attempt (prepared and unexpired, starting, running or unresolved, read
from `runs.list`) as `task_in_use` unless the caller passes `even_if_running`.
There is no undelete over MCP. `find_live_task` answers a read or completion of
a deleted task with `task_deleted` (its reason) or `task_merged` (the target,
parsed from the merge block), not `not_found`.
A merge cannot be one transaction — each store request is its own — so its
order is the guarantee: the target is written first with a `## Merged from
<item_id>` section per source (and the criteria and label unions, the most
urgent priority, highest severity and earliest due date), and only then is each
source deleted, conditionally on the revision whose content was copied. A
source edited mid-merge fails that condition and is copied again; a target
edited mid-merge is re-read and folded on top of; a target deleted mid-merge
stops every further delete. Re-running a partial merge recognises sections by
their text, so nothing is copied twice. Every check (reason, bounds, shared,
live runs, a done target with open sources, a locked target description) runs
before the first write, so a refusal writes nothing; any failure after the
first write is reported as `partial` with every source's outcome, never as a
bare error. `add_task` refuses a key that is the board id of a removed card
(`task_merged` / `task_deleted`) rather than filing a twin under it.
Agent overwrites honour the person's `locked_fields`: `place` refuses one that
would change a locked title or description as `field_locked`. Retry detection
(`ends_with_block`) matches only the last block a tool wrote, never text that
merely ends the logs.
`intake.rs::add_task` gates creation, never overwrite: `related_open_tasks`
pages `items.list` one open column at a time (bounded at 2,000 open cards, with
`scan_complete` reporting whether that was all of them) and treats a card as
related when it shares two significant title words, or one and a label that is
not that same word. Any related card not named in `reviewed_related` refuses the
add as `related_tasks_exist`, except the card the call names as its
`parent_task_id`: a subtask shares its parent's words by construction, so the
parent is read by being named and is exempt from that match. `place` accepts a board item id as the key under
`replace`, so related work can be folded into a card the person made on the
board; `keep_unsent` keeps every field the call did not send, so a fold-in never
resets the person's status, priority, owner, criteria or logs.
`workbench/lineage.rs` answers `items.lineage`: for a bounded batch of card ids
(at most 256, refused rather than cut), one read-only query over the store's
`parent` links returns each live card's live parent and how many of its live
subtasks are `done`. The card list omits `links`, so this is how the board
(`lineage.ts`, drawn by `TaskBoard.svelte`) shows "Subtask of ..." and "N of M
subtasks done". A card the store does not hold is left out of the answer and a
failed read throws; the board shows both as unknown and says so, never as
"0 of 0".
Real Git tests cover linked worktrees, distinct clones, malformed/bare/unavailable
checkouts, unborn/broken HEAD, changed sources, and branch changes at the same
commit. Observations do not lock external Git writers or identify an otherwise
identical clone substituted at the same path.

`TaskHandoffForm.svelte` prepares a selected saved revision and starts a
task-bound tab in the existing terminal dock without changing what is on
screen: `workbench/taskTerminal.ts::startTaskTerminal` queues the request and
`TerminalDock` hosts the open tab it waits for (`repoHosts.ts`, chosen by
`taskLaunches.ts::hostTabFor` for both `awaitedTabIds` and the panel's
`requestFor`), so the agent starts with the dock closed and the reader stays
on the task. The host is the checkout's own tab when open, else a trusted,
on-disk checkout of the same repository (`repoStore.familyOf`, by common Git
directory), so an agent in a fresh worktree opens no repository tab and is
bounded by the run and session limits, not the reader's tabs; the tab's
`checkout` makes a resumed conversation spawn and resolve links in its own
worktree. Only with no such checkout open is the checkout opened as a
background repository tab. A panel consumes a queued request only once its
tab holds a session slot (`sessionLifecycle` `admitted`/`refused`), so starts
racing for the last slots wait instead of being lost, and one strip holds up
to `MAX_STRIP_TABS` tabs, ended ones included, apart from the live session
limit (harness: `agent-capacity`). A terminal started out of sight spawns at
24 × 80 rather than at what xterm measures inside `display: none`
(`viewControls.ts::spawnGridSize`). Only `showTaskTerminal` — the pane's Show
terminal and the launch toast's action — brings it on screen, through
`focusTerminalSession`. It is the single implementation of a handoff:
`TaskAgentPanel.svelte` renders it in the task sheet's Agents pane, which lists
the attempts working now with the state of each one's terminal in this window
(`workbench/taskSessions.ts` joins the store's run with the renderer's session
registry and launch queue: running, starting, waiting for a slot, not
connected) above the ended attempts. Live attempts are read per holding state
(`client.ts::listLiveTaskRuns`), apart from the history page, and ordered by
`taskSessions.ts::attemptUrgency`. Each session's glance (`agentGlance`) joins
`terminal/sessionActivity.ts` — output recency and OSC title from the
session's own output path, and the agent's last notice from the alerts
worker's `gitpulse-session-attention` event, announced on its own 1 s
coalescing whatever the banner policy decided. The worker owns what each
session stands asking for (`alerts::Tracked::standing`): a hook event's
`bridge::Role` says whether it banners, only sets a state, or resolves one,
and resolving events (`prompt_submitted`, `tool_finished` matched by the
tool call's digest, `session_ended`, and the renderer's typed answer via
`cmd_session_attention_answered`) end it, withdraw its banner, and are
announced as `clear`. A page reads what stands through
`cmd_session_attention_standing` once it is listening — with the checkout's changed
count from its open repository tab (`checkoutChanges`, null for any status
not actually read). One attempt is judged in one place,
`taskSessions.ts::monitorAttempt`; the board's cards read the same judgement
per task (`taskAgentSummaries`) from `workbench/boardAgents.ts`, which reads
every task's holding runs and their pending requests (pending-filtered, since
the store lists a run's requests oldest first), polls only while one is live
and in front, and wakes on `workbench-changed`. A failed read clears the
marks. `TaskHandoffSheet.svelte` renders it
in a modal reached from a board card's context menu. The form resolves the working checkout from
the repository tabs Waylode already has open (falling back to the folder beside
the repository's git common directory, labelled as derived), re-reads the saved
task and refuses a revision that moved, and locks every control while a
preparation outcome is unknown so a retry replays the request it was given.
Settings are remembered across launches except `bypass`, which is downgraded
before it can be stored. `cmd_workbench_launch_terminal` probes the installed
provider's version/help and requested option values, writes a private temporary
brief, and delegates to the existing PTY manager with a native run observer.
The observer consumes the one-use claim immediately before spawn and records the
actual PID and OS creation identity before output can be delivered. Repeating a
launch attaches to the same live native binding; it cannot consume another claim.
The frontend's reconnect path preserves that process and its scrollback. Ended
attempts require an explicit new launch from task details.

Task launches normalize conflicting Git roots and child-only `DEVCOUNCIL_ROOT`
without changing global configuration or ordinary shells. Requested permission
modes are explicit argv; advanced bypass needs acknowledgment on each new attempt.
CLI help proves advertised controls, not effective account policy or containment
of an unrestricted child. These terminals remain user-controlled; managed runs
use the separate verified-configuration protocol below.

Manvi schema eight supplies the durable request binding for those protocols.
`AgentDecisions.svelte` reads one run's bounded request pages and verifies the
captured payload hash before saving Allow once, Deny or an answer. Saved decisions,
one-use delivery claims and provider resolution stay distinct. The renderer
cannot capture callbacks, consume claims or write provider resolution. The Go
client hashes exact capture/claim payloads; the canonical store owns revision,
identity and expiry checks shared by the inspector and notification eligibility.
Existing terminal handoffs have no structured callback producer yet. Opening the
request panel starts no model or process and reuses the visible run refresh.

Schema ten retains the terminal/managed distinction introduced in schema nine. Native
`workbench/managed_run.rs` prepares through the existing checkout validator,
spawns Codex through the profile Manvi host, requires preparation protocol version
two, and observes its process birth before initialization. Manvi then verifies
effective settings before sending one model turn. The UI cannot supply process evidence or
write provider progress. Manvi owns the stdio connection, effective configuration,
callback capture, one-use response and completion receipts. Managed launch retries
reuse the saved attempt; a stopped/restarted host cannot replay a consumed claim.
Known unstarted failures release capacity; uncertain launches retain it. A failed
handshake retains native process identity and a separate provider failure state.
Run history renders that failure without inventing a thread ID, and the durable
inbox classifies it as failure even when the helper's exit code is zero.

The inspector presents structured question fields and one-time approval/denial.
Complete request text remains available unchanged. Run lists omit output and
settings; those are loaded only when requested, with explicit retention limits.
The installed Claude Code 2.1.278 read-only path passed the native
Waylode-to-Manvi-to-provider test, which asserts the recorded configuration
carries that build's own handshake identity. The Codex path passed the same
tests against 0.153.4 when they were written; it is currently unverifiable on
this machine, whose Codex account rejects its configured model. Actual account
approval variants, escaped process descendants and full crash recovery remain
unqualified.

Process reaping evidence is carried separately from exit status. An unconfirmed
exit stays unresolved in the store. During shutdown, new work is refused while
already-owned native observers may persist receipts into the existing store; PTY
cleanup retains its slot until the callback returns. Private brief files are
removed on normal cleanup, and a crashed Waylode's are removed at the next
startup: the brief directory's name records its writer's pid and creation
instant, and `reconcile::sweep_briefs` removes it only when
`process_birth::running_since` says that writer is gone — never a symlink,
never recursively, never a directory holding anything but the brief.

A receipt the store refuses — closed, locked, a full disk — is not lost.
`workbench/receipts.rs` owns the observer's start/finish decision and, on a
refused write, journals the *observation* (start identity, exit, spawn
failure) to `run-receipts/{run_id}.json` beside the profile database. A store
request cannot be journaled instead: it needs the run's current revision, and
the read that supplies it fails with the store. Reconciliation replays the
journal through the same decision before it judges anything, so an observed
exit code beats `outcome_uncertain`; replay is idempotent through the fixed
per-owner request ids and the early returns for an ended run.

An owner that crashed never finishes its attempt, so `workbench/reconcile.rs`
releases attempts whose owner can no longer report, through the store's
`runs.reconcile`. It releases only on a definite *gone* from
`process_birth::{probe, running_since}`, which separate "no such process" from
"could not check": a recorded agent process must be gone by its creation
identity, and an attempt with no recorded process needs the launching Waylode
gone (or this process, after it already wrote `unresolved`) and no terminal host of
an earlier version listing it. Where such a host cannot be asked, only
`runs.release` with `acknowledge_uncertain`, which the renderer sends once the
person confirmed, releases it. A run whose PTY
this process still holds is never touched. The sweep runs at startup and once
before a `checkout_busy`/`capacity_reached` refusal is returned, and the run
history's **Release checkout** asks for one run and shows the host's reason when
it keeps it. A released attempt is `exited` with `outcome_uncertain`, no exit
code, and the `run_unresolved` inbox notice. The renderer cannot call
`runs.reconcile`; it is host-only. A managed attempt with no recorded process
was never activated, and is judged by Manvi's own contract: it stops the
provider before recording such an attempt `unresolved` (released at once), and
abandons one not activated within five minutes (`starting` is released
`MANAGED_ACTIVATION_GRACE_SECS`, ten minutes, after `claimed_at`). Before that,
an owner of the form `manvi-{pid}-{nanos}-{token}` is released once that Manvi
is gone — a rule only for attempts never activated, which have run no turn.
A provider driven as Manvi drives it exits when its driver is killed, but not
always at once (measured 2026-10-07 by SIGKILLing a driver speaking Manvi's
argv and frames at each point, over real accounts): before any turn
and with the model request in flight it goes within about ten seconds (Claude
Code 2.1.292: 8.9 s; Codex 0.153.4: 1.0 s), and Claude Code with an approval
pending in 12 s — but while a tool is running it lives until the tool returns
(53.6 s for a `sleep 45`). Codex's tool and approval cases are unmeasured: its
configured model is refused on this machine's account. An activated attempt is
therefore judged by its recorded provider process, never by its Manvi. Run
history uses bounded newest-first metadata pages and polls active attempts only
while the inspector is visible.

Board counts use indexed repository links, deduplicated workspace membership and
FTS hits with explicit bound filters. Scoped searches evaluate their full-text
match set once. Page selection precedes body formatting and includes at most one
lookahead row; sorting discarded candidates cannot expand detail-field processing
across the profile. The native adapter consumes this same canonical query code.
See [the archived data-layer measurements](https://github.com/bharathvbcr/GitPulse/blob/16483b7de2b5c74003c7e7af046f7142ece7699b/docs/archive/AGENTIC_WORKSPACES_BENCHMARK.md) for normal and
stress fixtures, regression evidence and the remaining desktop resource checks.

Text saves persist a debounced queue entry before a coalesced wake hint reaches
the lazy profile Manvi host. A failed wake is shown separately from the successful
save. Manvi owns provider selection, one active generation, quota, cancellation and
restart recovery. Waylode's profile controls select automatic settings and expose
status; visible boards share one active-work timer, with none for idle, paused or
hidden views. Activating the board resumes previously queued work. Newest-first
proposal history exposes automatic results for explicit selected-field acceptance.

Manvi schema six records private activity entries with their source transaction;
schema seven adds profile notification settings and durable delivery/activation
records. One native coordinator claims an eligible notice before the macOS API
call. Uncertain submissions cannot automatically replay. Saved activations open
current task data in a separate review view; closing it does not accept work.
Preferences include local quiet hours, sound, hidden/minimized delivery and
workspace/repository/task mutes. Disabled delivery has no periodic wake; enabled
delivery checks five-second batches of at most three. See
[native notifications](NATIVE_NOTIFICATIONS_ADAPTER.md) for the callback crash
window, installed-platform qualification and explicit unsupported platforms.

The current implementation includes controlled-provider browser verification and
real native-to-Go/provider transport tests. Broader managed-agent qualification,
installed OS notification proof,
the complete workspace/task interaction set and whole-application performance
qualification remain open. See [the implementation contract](https://github.com/bharathvbcr/GitPulse/blob/90362c2eaee356294574da6427a637c048fbcf18/docs/AGENTIC_WORKSPACES_PLAN.md)

---

## 8. Editions & Public/Private Repository Separation

- **Waylode Primary (`bharathvbcr/GitPulse`, `MIT OR Apache-2.0`)**: All local ADE code, local DevCouncil engines (`devmap`, `dcstore`, `dcverify`, `dcgrep`, `dcredact`, public OSS PR Gate), local Manvi runtime/policy enforcement/JSON audit export, local MarkDev/Graft, and BYOK compute (`SSH` runners, `cloud_vms`, user provider keys) require zero sign-in (`requires_sign_in: false`) and contain zero paywall or billing code.
