# Reusable modules and coordinated updates

**DevCouncil** is **components and modules**. **Manvi** wraps those
components into a harness. **Waylode** uses Manvi for policy, workbench, and
agent hosting, and DevCouncil components for code intelligence and related
analysis. The stack is modular: update one module at a time, or take only the
subset an app needs.

DevCouncil supplies reusable Rust libraries and a process API. Manvi supplies
a Go embedding API and a language-independent NDJSON sidecar. They are not
dynamic shared-library plugins: changing a linked Rust or Go implementation
requires rebuilding its host. A compatible sidecar can be replaced by changing
the configured executable and restarting it.

## Choose the integration boundary

| Need | Canonical owner | Integration in Waylode |
| --- | --- | --- |
| Parse, resolve and build a code index | DevCouncil `devmap` CLI | Bounded CLI calls in `src-tauri/src/devmap/cli.rs` |
| Read and query a persisted index | DevCouncil `devmap-store`, `devmap-query`, `devmap-resolve` | Vendored Rust path dependencies with `default-features = false` |
| HTML map and graph projection | DevCouncil `devmap-query` | Same upstream projection; HTML assets live inside the crate |
| Repository execution task/lease reads and credential redaction | DevCouncil `dc-store`, `dc-redact` | Vendored Rust libraries (Manvi wraps the same modules in the harness); execution tasks and leases remain read-only in Waylode |
| Test-path classification (`role_of`) | DevCouncil `dc-glob` (`is_test_path`, `protocols/test-paths/v1.json`) | Vendored Rust library; commit drafting delegates test-path classification instead of keeping a private copy |
| Profile workspaces, tasks, briefs and run records | DevCouncil `dc-store` workbench API (wrapped by Manvi for hosted runs) | `cmd_workbench_request` calls vendored `dc-store` in-process against a separate profile database; DevCouncil owns `WORKBENCH_SCHEMA`, revisions, and receipts, while Manvi wraps `dc-store` for managed sidecar runs |
| Task suggestions and managed agent hosting | Profile Manvi host | Waylode presents proposals and run controls; Manvi owns provider execution and request/decision delivery |
| Manvi delegation: launch check, code brief, affected tests, board run, redaction | DevCouncil `devmap-query`, `dc-store`, `dc-redact` | `src-tauri/src/mavi/delegate/council.rs` calls the vendored crates through `codeintel`, the workbench and the ledger. A delegated Claude Code or Codex thread is recorded as a run of kind `mavi`, only in a repository already on the board; the board shows such a run but cannot start one |
| Policy, local-model discovery and chat preparation | Manvi `serve` | Protocol v1 in `src-tauri/src/harness/`; advertised `hello.ops` capabilities |
| Code intelligence through a process boundary | Manvi `serve.DevmapModule` | Available to other hosts through `devmap.status` and `devmap.query`; Waylode retains its in-process readers |
| Additional vendored DevCouncil & MarkDev crates | DevCouncil / MarkDev | `src-tauri/vendored/` carries 20 crates total (`dc-evidence`, `dc-glob`, `dc-grep`, `dc-lappi`, `dc-parse-repair`, `dc-proc`, `dc-redact`, `dc-regress`, `dc-regress-store`, `dc-store`, `devmap-analyze`, `devmap-extract`, `devmap-query`, `devmap-resolve`, `devmap-store`, `mcp-negotiation`, and MarkDev `markdev-highlight`, `markdev-html`, `markdev-md`, `markdev-vault`) — manifest tracked in `VENDOR.json` |
| Mobile E2EE protocol & Go gusset check | Waylode | `src-tauri/crates/waylode-protocol` (the protocol `apps/mobile/` shares; its native binding is not shipped yet) and `go/cmd/gusset-check` (`bun run gusset:check`) |

The module owner implements behavior once. Host adapters translate their UI or
transport types; they do not copy policy decisions, schema migrations, parsers
or HTML assets into independent implementations. Where a Waylode safety check
intentionally diverges from a shared helper, that boundary exception is
documented explicitly:
[`parse_git_version`](../src-tauri/src/engine/git_cli/preflight.rs) remains
local instead of delegating to `dc_proc::GitVersion::parse` because Waylode
requires overflowing patch components to fail closed (not saturate to `0`),
requires pre-release builds such as `2.45.1-rc1` to compare cleanly against
`MIN_CLONE_GIT_VERSION`, and accepts major-only `git version 3` output.

```mermaid
flowchart TD
    subgraph DevCouncil["DevCouncil (Components & Modules)"]
        direction TB
        DCLibs["Rust Libraries (16 vendored):<br/><code>dc-*</code> (10) · <code>devmap-*</code> (5) · <code>mcp-negotiation</code>"]
        DCCLI["Process Tools:<br/><code>devmap</code> CLI (build, search, impact, explore)<br/><code>devmap serve</code> (background watcher daemon)"]
    end

    subgraph Manvi["Manvi (Wrap & Harness)"]
        direction TB
        ManviWrap["Go Embedding & Harness Wrap"]
        ManviSidecar["<code>manvi serve --posture host</code> (NDJSON stdio)"]
        ManviPolicy["Policy Evaluation Engine (8 decision statuses)"]
        ManviWorkbench["Workbench API wrap of <code>dc-store</code>"]
        ManviAgents["Managed Agent Hosting (Claude Code · Codex)"]
        ManviWrap --> ManviSidecar
        ManviSidecar --> ManviPolicy
        ManviSidecar --> ManviWorkbench
        ManviSidecar --> ManviAgents
    end

    subgraph WaylodeHost["Waylode Desktop Host"]
        direction TB
        UIHost["Svelte 5 UI (Work · Manvi · Code · History · Insights)"]
        RustIPC["Rust Core (659 Handlers, Tauri 2 IPC)"]
        InProcessReaders["In-process Vendored Readers (20 crates)<br/>(<code>src-tauri/vendored/</code>)"]
        CLIGate["Live Indexing Gate & Daemon Probe<br/>(<code>src-tauri/src/devmap/</code>)"]
        HarnessClient["Harness Client & Grants<br/>(<code>src-tauri/src/harness/</code>)"]
        WorkbenchCmd["Workbench Bridge<br/>(<code>src-tauri/src/workbench.rs</code>)"]
        HeadlessBins["<code>wl</code> · <code>waylode-mcp</code> (113 tools)<br/><code>waylode-ptyd</code> (proto 6) · <code>waylode-hook</code> · <code>wayloded</code>"]

        UIHost --> RustIPC
        RustIPC --> InProcessReaders
        RustIPC --> CLIGate
        RustIPC --> HarnessClient
        RustIPC --> WorkbenchCmd
        RustIPC --> HeadlessBins
    end

    DCLibs -.->|Vendored Path Deps| InProcessReaders
    DCCLI <-->|CLI build/search & socket probe| CLIGate
    DCLibs -.->|Wrapped by Manvi| ManviWorkbench
    ManviSidecar <-->|NDJSON Stdio v1 protocol| HarnessClient
    DCLibs -.->|In-process dc-store CRUD| WorkbenchCmd
```

### Integration Sequence: Policy & Workbench

```mermaid
sequenceDiagram
    autonumber
    participant UI as Svelte 5 UI
    participant Rust as Waylode Rust Core
    participant Manvi as manvi serve (Sidecar)
    participant DevCouncil as dc-store / DevMap
    participant Git as Git Engine / CLI

    Note over UI,Manvi: 1. Policy Gate Evaluation (Mutating Git Actions)
    UI->>Rust: Request mutation (commit, push, rebase)
    Rust->>Rust: Evaluate local policy grants
    alt No cached grant
        Rust->>Manvi: NDJSON request (guard_command / guard_file)
        Manvi->>Manvi: Evaluate policy gate (8 decision statuses)
        Manvi-->>Rust: Verdict (Allowed · Demoted · Granted · Widened · Degraded · Warned · Blocked · Unchecked)
    end
    alt Blocked
        Rust-->>UI: Refusal & rationale
    else Allowed / Demoted / Warned / Unchecked
        Rust->>Git: Execute command / sanitized variant
        Git-->>Rust: Execution output
        Rust-->>UI: Success & ledger event
    end

    Note over UI,DevCouncil: 2. Profile Workbench & Tasks (in-process, no sidecar)
    UI->>Rust: cmd_workbench_request (Tasks / Briefs CRUD)
    Rust->>DevCouncil: Store::workbench_request on the vendored dc-store
    DevCouncil-->>Rust: Revisions, receipts & membership
    Rust-->>UI: Reactive store update
```

Board CRUD never crosses the Manvi seam: `cmd_workbench_request`
(`src-tauri/src/workbench.rs`) calls `query()`, which calls the vendored
`dc-store` in the Waylode process. `manvi serve` carries the policy gate and,
for launches, the managed-run and enhancement operations; the ops Waylode names
and the shapes it sends are pinned by `contracts/serve.ops.schema.json`, which
Manvi generates from its Go types and `scripts/serve-ops-contract.test.ts`
checks the Rust side against.

## Integrate or replace a module

For a Rust host, a dependency declaration selects the existing query library:

```toml
devmap-query = { path = "../DevCouncil/rust/devmap-query", default-features = false }
```

That line is suitable for a local multi-repository workspace. A distributed
host must package the dependency closure or pin its Git source. Waylode's
vendor command packages that closure and resolves workspace inheritance, so a
standalone clone builds without sibling checkouts. Updating a linked crate
still requires rebuilding Waylode; an ABI-incompatible library cannot be
hot-swapped by changing a path.

For a Go host, Manvi's `serve.Options.Modules` accepts modules implementing
`Configure(*serve.Router) error`. `Router.Register` adds a named operation;
`Router.Replace` explicitly replaces an existing one. The router is scoped to
the server instance. `serve.DevmapModule.Client` is an interface, allowing a
host to provide the stock devmap process client or an adapter implementing
the same status and advanced-query contract. See Manvi's
`manvi/serve/module.go`, `manvi/serve/devmap.go` and embedding documentation
for the compiled examples and configuration guarantees.

For a non-Go host, start `manvi serve --posture host`, send one JSON request
per line, and negotiate `hello` before using advertised operations:

```json
{"id":"hello-1","op":"hello","params":{"protocol":1,"host":"my-app"}}
```

Waylode already supports executable overrides:

```sh
WAYLODE_DEVMAP_BIN=/absolute/path/devmap WAYLODE_MANVI_BIN=/absolute/path/manvi bun run tauri dev
```

Its saved tool configuration serves GUI launches that do not inherit the
shell's environment. Explicit broken overrides are errors; a missing optional
tool and a malfunctioning configured tool are different states. Setup can
install DevMap alone, the analysis suite, or the full DevCouncil host from the
documented scripts (copy, or Run in Terminal). Disable hides a tool without
deleting it; Uninstall removes only a binary Waylode placed in its app bin
directory. There is no uv / Python install path.

## Per-repository initialization

Opening a repository is the whole setup. When a repository is trusted and
becomes an open tab, Waylode does three things without asking, because none of
them can appear in that repository's `git status`, its diff, or a commit:

1. **Ignore hygiene.** `devmap build` leaves its state directory untracked and
   nothing in the toolchain ignores it, so an automatic index would put a
   permanent `?? .devmap/` in the view this application exists to render. The
   resolved state directory — whichever `devmap_extract::paths` selects, so a
   legacy `.devcouncil` tree is handled where the CLI actually writes — is
   added to `$GIT_COMMON_DIR/info/exclude`, which is per-clone, never
   committed, and reaches linked worktrees through the common directory.
   `.gitignore` is deliberately not touched: it is tracked content in a
   repository the application does not own. An existing project rule that
   already covers the directory is honoured rather than duplicated, the pattern
   is anchored to the repository root so a nested directory of the same name
   stays visible, and git is asked again after the write — a pattern a later
   rule re-includes is reported as a refusal, never as a success.
2. **The index itself.** The live gate escalates to `devmap build --manifest`
   whenever a consumer artifact is absent or the CLI sets `rebuild_required`.
   A plain `devmap build` writes the database only, so the incremental path
   could previously run to completion and leave Code → Map with no document —
   including on the first build of every newly opened repository. Store
   freshness is not evidence about the artifacts beside it: a repository whose
   `repo_map.json` is deleted still reports `is_fresh: true`.
3. **The workspace registry.** The open-tab set is written into the active
   repository's registry, which is what cross-repository symbol search and
   import-link candidates read.

Initialization writes no state for a tool that is not installed, and writes
none at all when the state directory could not be hidden — creating exactly the
untracked directory the first step failed to prevent would be worse than
declining.

That refusal is remembered, but only as far as it stays true. A run that
stopped short because `devmap` was absent still *succeeds*, so treating it like
a finished one made installing devmap a no-op for every repository already
open: cross-repository search kept answering "nothing" for the rest of the
session. The tool probe — the one call every install path and every tool-aware
surface makes — drops those results as soon as it sees devmap present, which
covers an install made in this app and one made in a terminal alike. Shortfalls
an install cannot fix, such as a refused exclude, are deliberately left alone
by that signal and retried when the open-tab set next changes; clearing them on
every probe would re-initialize an unfixable repository each time a panel
opened.

## Indexing the whole fleet, once

The automatic path indexes what you are looking at. That is the right default —
`devmap build` saturates its cores, and nobody wants eleven graphs rebuilt
because eleven tabs are open — but it serves the first run badly: installing
devmap against a workspace that is already full of tabs leaves every one of
them un-indexed until it is visited. **Fleet → Index all** does them in one
pass, one at a time, abortable between repositories.

Sequential is not timidity. A build takes the store's writer lock, which
`devmap serve` also takes, so overlapping builds queue on the lock instead of
finishing sooner. Repositories that are already current are reported as such
rather than rebuilt, a build that fails carries the kernel's own reason, and a
sweep that could not run at all — no devmap — says that for every repository
instead of reporting zero indexed. The sweep never claims the whole fleet when
it did part of it: the summary carries both numbers whenever they differ.

## Where a `devmap serve` daemon is running, the gate stands down

```mermaid
flowchart TD
    RepoOpen["Repository Opened / Tab Focused"] --> IgnoreCheck["1. Exclude Hygiene:<br/>Ensure .devmap/ in $GIT_COMMON_DIR/info/exclude"]
    IgnoreCheck --> ProbeSocket["2. Probe Daemon Socket:<br/>Path from devmap serve --print-socket-path"]
    
    ProbeSocket -->|Socket Connects & Pending > 0| StandDown["Daemon Active & Work Queued:<br/>Answer skip_daemon (Avoid 2nd writer lock)"]
    ProbeSocket -->|Socket Absent or Idle| CheckCLI["3. Consult CLI Status:<br/>devmap status --json"]
    
    CheckCLI --> CheckArtifacts{"Are artifacts missing?<br/>(repo_map.json missing or rebuild_required?)"}
    CheckArtifacts -->|Yes| BuildManifest["Run devmap build --manifest<br/>(Full rebuild + manifest generation)"]
    CheckArtifacts -->|No, but stale| BuildDb["Run devmap build<br/>(Database-only incremental update)"]
    CheckArtifacts -->|No, store is fresh| UpToDate["Index Current:<br/>Serve queries via in-process readers"]

    BuildManifest --> UpToDate
    BuildDb --> UpToDate
    StandDown --> UpToDate
```

`devmap serve` watches the tree itself, enqueues what changed, and rebuilds
inside its own process. Where one is serving, Waylode's poll-and-build loop is
not merely redundant — it is a *second writer* for the same store lock. The
live gate therefore probes the daemon over its IPC endpoint (one JSON line in,
one out; the endpoint path comes from `serve --print-socket-path`, never
re-derived here, because two implementations of that hash which disagree each
start a daemon against the same store and neither side can see it) and answers
`skip_daemon` when it finds work already queued.

Three deliberate limits, each measured against a running daemon rather than
assumed:

* The stand-down is gated on **queued work**, not on the daemon being alive. If
  the CLI says the store is stale and the daemon reports nothing pending, the
  two disagree — the daemon's watcher did not see the change — and standing
  down would leave the index stale with nobody rebuilding it.
* **Schema decisions stay with the CLI.** A daemon's `status` reply carries
  `is_fresh`, `degraded_reason` and the generation counts, but not
  `schema_outdated`, `rebuild_required` or `schema_relation`. Trusting it for
  everything would blind the gate to exactly the state it exists to see.
* **Consumer artifacts stay with us.** The daemon persists generations to the
  store; it never writes `repo_map.json`. A missing artifact still takes
  `build --manifest`, whatever the daemon is doing.

On Windows the daemon speaks a named pipe, and Waylode has no client for it
yet; the probe says so rather than reporting "no daemon", because those are
different claims.

A schema-behind store is migrated by a full rebuild when, and only when, the
CLI's `rebuild_required` says a rebuild fixes it. `newer`, `foreign` and
`unsupported` stores are refused with the CLI's own remedy, because rebuilding
a newer store would downgrade a database a newer reader owns. The degraded-text
fallbacks that let an older binary report an obsolete payload never authorize a
rebuild of an *outdated schema*: that field is the only thing that carries
migratability.

## Agent-host integration is separate, and previewed

`devmap integrate <host>` writes `AGENTS.md`, `CLAUDE.md`,
`.cursor/rules/devmap.mdc`, project MCP entries, skills and hook configuration
— tracked content — plus a machine-wide MCP registration in the user's home
directory. None of that happens because a tab was opened. **Settings → Agents**
runs `--dry-run` and renders the resulting change list; applying is a separate
click. The two counts stay separate, because the command has no flag to write
the project assets without the global registration and agreeing to add guides
to a project is not agreeing to edit `~/.claude.json`. A guide the kernel
reports as `not_ours` is a file the user wrote; it is surfaced as protected and
left alone.

## What is installed, and whether it is what answers

`devmap` and `manvi` are the two binaries Waylode installs and manages. The
setup wizard also offers `dcstore`, `dcverify`, `dcgrep` and the Go host, and
those are probed too — by running them, not by stat-ing a path. `dcstore` is
not cosmetic: `manvi serve --workbench-db` resolves it from `PATH`, so the
profile workbench and managed runs fail without it.

Three of those components reject `--version`, so presence and version are
reported as separate facts and a component that ran but cannot name itself is
not shown the same as one that is absent. `devmap doctor`'s installation
warnings are surfaced beside the inventory: every `*_warning` field the payload
carries, ordered by consequence — the ones that change *which binary answers*
first — with any field Waylode does not recognise kept at the end rather than
dropped. That sweep is the contract, not a list of field names: a hand-written
list is how `stray_state_warning` fired on a user's machine into a panel that
said `devmap doctor` found nothing to report. Each warning is bounded for
display and says so with both numbers when it is shortened, because
`stale_server_warning` enumerates one process id per running `devmap mcp` and
is unbounded at the source. Doctor needs a trusted repository to run in;
without one the panel says health was not checked rather than showing an empty
list.

Doctor is spawned with the child `PATH` the rest of the app uses — the
inherited value plus the GUI-launch fallback dirs. It has to be: doctor
resolves the bare `devmap` command that host MCP configs name against *its own*
`PATH`, so a Dock-launched Waylode handing it launchd's minimal
`/usr/bin:/bin:/usr/sbin:/sbin` made it report the binary Waylode had just
resolved as missing, under a heading that reads as the user's broken install.

## Compatibility and evidence

Devmap's JSON status includes `host_contract_version`, `binary_version`,
`expected_schema_version`, `schema_relation`, `reader_ready`, `query_ready`,
and `capabilities`. Require a compatible store and query readiness before
interpreting query results. A missing, stale, foreign or newer database is not
an empty successful query. Preserve response counts and truncation/incomplete
walk fields when presenting results. A newer database requires a matching or
newer reader; do not downgrade the database to fit an older binary.

`query_ready` establishes schema compatibility and a committed generation;
freshness is separate. Check `is_fresh` and show `degraded_reason` even when a
query can run. Consumers requiring current results must refuse a stale index.

Status also carries nullable `source_freshness` and `analyzer_freshness`.
`true` means that check passed, `false` means a mismatch was observed, and
`null` means it was not verified. A parser-free reader such as Waylode links
no grammar, so it compares stored payload stamps against devmap-extract's
recorded grammar identities (`PAYLOAD_GRAMMAR_IDENTITIES`, pinned upstream to
the compiled grammars) and can certify analyzer identity. Overall `is_fresh`
requires both checks to pass, no pending edits, and no store degradation.
Retain `freshness_reason` in Waylode responses (the CLI calls it
`degraded_reason`); analyzer uncertainty must not hide a source mismatch.

Repository-map marker metadata includes `inventory_complete`,
`inventory_source`, `inventory_entries_examined`, `inventory_files_total`, and
`inventory_unreadable_count`. A computed inventory can still be incomplete.
Git discovery is bounded to 50,000 eligible paths and has no depth ceiling;
non-Git discovery retains depth, directory, frontier, entry and cooperative
time limits. The unreadable-path list is capped at 64 while its count reports
all observed failures. Completeness applies to the declared marker policy,
not to parser, call-graph, or dynamic-language coverage.


The host contract is a separate compatibility axis from the database schema,
the code-graph JSON schema and the application's release version. Manvi's
NDJSON protocol is another independent axis. Additive result fields can be
ignored; unsupported operations and incompatible protocol majors must be
reported. An installed binary reporting the right release version alone does
not prove it was built from the current worktree.

Artifact location is also part of integration. Waylode delegates database,
repository-map and graph paths to `devmap_extract::paths`, the CLI's canonical
owner. Its precedence is `DEVMAP_HOME`, an absolute `DEVMAP_STATE_ROOT`, an
existing `.devmap`, an existing `.devcouncil`, then the default `.devmap`. An
absolute `DEVMAP_HOME` is one directory used as given, so every checkout shares
it. `DEVMAP_STATE_ROOT` gives each worktree its own directory,
`<DEVMAP_STATE_ROOT>/worktrees/<leaf-slug>-<sha256-prefix>`; a `devmap` binary
from before that variable ignores it. A legacy-only repository continues
to work. If both directories exist, the standalone index wins consistently
across the CLI, desktop and MCP readers. Configure an override for the intended
repository; it selects the artifact location explicitly.

Security impact: the new update path refuses symlinked/non-regular module
sources, preventing unintended content outside a crate from being packaged.
No application permission or default policy is widened. A trusted embedding
application that deliberately replaces a Manvi policy handler owns that policy
decision; remote NDJSON requests do not configure module registration.

Waylode also bounds sidecar output while no request is running. Its canonical
stdout pump retains at most eight frames (32 MiB at the per-frame ceiling),
plus the frame currently being read. Queue overflow kills and reaps the child
instead of leaving an unbounded buffer behind an apparently idle connection.

## Update the toolchain

1. Validate and commit the canonical DevCouncil and Manvi sources first. Their
   own workspaces run their library tests; Waylode's vendored copies omit
   upstream test targets and development dependencies explicitly.
2. From Waylode, synchronize all crates with `bun run vendor`. Roots are
   discovered from sibling checkouts, or selected with
   `GITPULSE_DEVCOUNCIL_ROOT`, `GITPULSE_MANVI_ROOT` and
   `GITPULSE_MARKDEV_ROOT`. Use
   `bun run vendor -- --crate=devmap-query` for one deliberate scoped update.
3. Run `bun run vendor:check` without allowing drift. This checks local hashes,
   the full upstream file set (including deleted files), and the resolved Cargo
   manifests. `comparable: false` means an upstream comparison could not run.
4. Refresh the installed devmap/Manvi binaries from those validated sources.
   Run `bun run check:vendor-schema`, then `bun run ci:local` against the final
   Waylode snapshot.
5. Rebuild the native app and, for a source checkout, refresh MCP with `bun run mcp:install` (an app install picks up the bundled binaries it links through Connect). Verify
   `bun run mcp:doctor`, installed file hashes and a real code-intelligence
   query. Restart long-lived host processes to load the replacement binaries.

The vendor command prepares all selected crates before touching the current
tree. A preparation failure preserves it byte-for-byte. A directory lock
rejects concurrent updates; the previous tree is restored if final installation
fails. A process killed during the two directory renames can leave recovery
state in `src-tauri/.vendor-lock/previous`; inspect and restore that tree before
removing the lock. This is recoverable replacement, not a claim of power-loss
atomicity or a transaction shared with Cargo readers.

The canonical full gate intentionally permits upstream drift while checking
local copies, because unrelated sibling edits may be in progress. That is why
the explicit strict vendor check above remains a required coordinated-update
step.
