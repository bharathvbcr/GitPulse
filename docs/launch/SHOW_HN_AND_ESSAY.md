# Waylode — Show HN Kit & Technical Engineering Essay

> Launch-ready Show HN submission kit and engineering essay for **Waylode** (also called **"Whale"** out loud). All metrics match `HEAD` (`33c6e0862`) and `scripts/documented-counts-contract.test.ts`.

---

## Part 1: Show HN Kit

### Title options (pick one; all <= 80 chars)

1. `Show HN: Waylode – Local-first Rust/Tauri workspace for parallel coding agents` (78 chars)
2. `Show HN: Waylode – Run 4–10 coding agents with stacked code graphs & a load gate` (80 chars)
3. `Show HN: Waylode (Whale) – Open-source ADE with CoW worktrees and pure-ODB merge` (80 chars)

---

### Submission links

- **Primary URL:** `https://waylode.vbcr.dev/`
- **Live Browser Demo (zero install; works on Linux & Windows too):** `https://waylode.vbcr.dev/waylode-app/index.html`
- **GitHub Repository (`MIT OR Apache-2.0`):** `https://github.com/bharathvbcr/GitPulse`
- **macOS Beta (`v0.2.0-beta.1`):** `https://github.com/bharathvbcr/GitPulse/releases/tag/v0.2.0-beta.1`

---

### Candid Maker's First Comment

Hey HN — I built **Waylode** (also called **"Whale"** out loud), an open-source (`MIT OR Apache-2.0`), local-first Rust/Tauri 2 + Svelte 5 desktop workspace and Git client for supervising 4–10 parallel coding agents across repositories.

If you're on Linux/Windows or just want to poke at the UI without installing a macOS `.dmg`, there's a zero-install live browser build here: https://waylode.vbcr.dev/waylode-app/index.html

**Why I built it:**
Most agentic coding tools are organized around a single chat transcript. That works for one agent in one checkout, and breaks down as soon as you run 4–10 Claude Code, Codex, Antigravity, or Manvi sessions at once:
1. Ten `git worktree` checkouts duplicate tens of gigabytes of `target/` and `node_modules/` and waste I/O re-indexing code graphs.
2. Two agents in separate worktrees edit the same file (or change a function signature and a call site) and only discover the break at merge time.
3. Six parallel `cargo build` or test runs thrash memory/swap until macOS beachballs.
4. Merging 4–10 finished worktrees turns parallel coding back into serial manual cleanup.

**What Waylode puts in one local-first window (and over 83 MCP tools: 72 `waylode_*` + 11 `devmap_*`, 4 prompts, 12 resource facets):**
- **Code Index Integration (*Whale Sonic* · DevMap `StackedStore`, on `main` / upcoming 0.2.0):** Shares a sealed (`0444`) `base.sqlite` + mmap `.csr` snapshot across worktrees (`stack_lease.json`) with lazy per-worktree Tree-sitter `delta.sqlite` overlays, layered blast radius (honestly disclosing `unattributed` lines), backward regression suspects, confidence-tiered dead symbols (`0.9` vs `0.4`), and affected tests driving scoped `CI:local` (failing closed to the full suite when freshness degrades).
- **Cross-Vendor A2A & 3-Layer Collision Radar (*Whale Song* & *Whale Pod*):** Discovers live unlaunched `claude`, `codex`, `antigravity`, `devcouncil`, and `manvi` sessions; pairs them with a `0600`-flocked cross-vendor peer mailbox (`waylode_agent_*`), structured asks (`waylode_inbox_*`), and 3-layer collision detection (claims, 1-hop CSR call graph, ODB `git merge-tree`) enforced by a `PreToolUse` guard hook. You can also use `waylode-mcp` + `waylode-hook` headlessly inside Claude Code or Codex before adopting the desktop UI.
- **Load & Agent Scheduler:** Memory-pressure agent launch admission (admits, queues, or sheds with a human **Admit anyway** override), build slot leases & queue, one-click idle session parking, macOS `PRIO_DARWIN_PROCESS` background QoS isolation + shared git spawn gate, live CPU/GPU/memory/thermal/storage host-load strip, and APFS `clonefile` dependency caches (`1.8 MB` private bytes out of `66 GB` logical vs `26.7 GB` cold build on Waylode's own repo — `worktrunk` already does CLI APFS CoW cleanly, and we pair CoW with the load governor, `StackedStore`, and merge train).
- **Pure-ODB Merge Train & Full Native Git GUI (on `main` / upcoming 0.2.0):** AIMD batched Land Queue (`git merge-tree --stdin` + CoW scratch verification), pure-ODB Conflict Proposals (`refs/gitpulse/proposals/`), `git replay` branch stack restacking with a disjoint-dirty fast path, lane-solved commit graph (`~41 ms` lane solve on 100k synthetic commits), 3-way conflict editor, reflog with undo, and GitHub PRs/Actions.
- **5 Views, 11 Sections & Verification-Gated Tasks:** Work (`Overview · Remote · Tasks`), Mavi (structured threads with inline approvals), Code (`Explorer · Map`), History (`Graph · Diff`), Insights (`Pulse · Coverage · Health · Storage` — 13 Health sections, 7 parsed coverage formats), persistent `waylode-ptyd` terminal splits, and Manvi's 8-status command gate + CAS pre-op undo (`refs/gitpulse/ops/`).

**Honest caveats & current limits:**
- **macOS tested only:** Release CI builds Linux and Windows binaries too, but they are untested so far — do not treat them as supported yet.
- **Ad-hoc signed beta:** `v0.2.0-beta.1` is not notarized; on macOS you need `xattr -dr com.apple.quarantine /Applications/Waylode.app` if you choose to trust it.
- **`v0.2.0-beta.1` vs `main`:** The `v0.2.0-beta.1` release pre-dates `StackedStore`, Mavi threads, the AIMD Land Queue, pure-ODB Conflict Proposals, and `git replay` restacking, which are on `main` for the upcoming 0.2.0 release.
- **No cloud runners & local-first telemetry posture:** No account or sign-in required, and no analytics dependency is added in `Cargo.toml` or `package.json`, though a full network audit is still pending (git remotes, GitHub, and your configured model CLIs still use the network).
- **Safety boundaries:** A git worktree is NOT an OS sandbox; Antigravity sessions get no `PreToolUse` guard from Waylode; `dc-redact` checks commits Waylode makes, not an agent's own raw `git commit`.

Would love blunt feedback from anyone running 4+ parallel agents — especially on what breaks first for you (collisions, merge queues, stale context, or machine load) and whether the headless `waylode-mcp` + `waylode-hook` wedge is useful on its own.

---

### Tough HN Q&A Prep

1. **"Wait — `worktrunk` already does APFS `clonefile` CoW worktree caches. What's new here?"**
   > `worktrunk` (`max-sixty/worktrunk`) is great and we credit it explicitly in our docs. Two limits hit once you run 4–10 agents at once: (1) when an active build holds `<target>/<profile>/.cargo-lock`, whole-directory `target/` cloning has to skip `target/` to avoid racing half-written `.rmeta`/`.rlib` files; and (2) CoW alone doesn't give agents a shared AST code graph (`StackedStore`), cross-vendor A2A + 3-layer collision radar, memory-pressure build scheduling, or a pure-ODB batched merge train.

2. **"Why Tauri 2 instead of GPUI / native Swift / Electron?"**
   > Rust owns git sandboxing, lane solving, SQLite/DevMap queries, `portable-pty` (`waylode-ptyd`), and host-load scheduling; Svelte 5 handles the 5 views and Canvas/WebGL terminal dock over a type-checked IPC boundary (`330+` native commands verified by `check:ipc` and `check:types`). Using Tauri 2 uses the OS webview rather than bundling Chromium, though we deliberately publish no memory or speed comparison against Electron apps because we haven't run a controlled benchmark.

3. **"Isn't sharing SQLite across worktrees via hardlinks or symlinks dangerous?"**
   > Yes — hardlinking `.sqlite` across worktrees (`nlink > 1`) corrupts WAL/SHM state on the first concurrent write. Waylode never hardlinks mutable SQLite databases. `StackedStore` writes `stack_lease.json` pointing to a **sealed (`0444`) read-only** `base.sqlite` + mmap `.csr` snapshot under `<git-common-dir>/devmap/bases/`, and stores uncommitted per-worktree Tree-sitter diffs + tombstones in a separate lazy `delta.sqlite` (strict zero write-on-read). An earlier legacy JSON pointer/overlay prototype had sync/CLI gaps, so it was retired and is actively refused on `main`.

4. **"Doesn't 'local-first' break as soon as Claude Code or Codex phones Anthropic/OpenAI?"**
   > Yes, your configured agents talk to their model providers (unless you point Manvi's `work.assist.complete` at a loopback Ollama/LM Studio server). Waylode itself has no Waylode cloud server, requires no account, and adds no analytics dependency in `Cargo.toml` or `package.json`. We intentionally avoid claiming total network silence until a full network audit of every crate/webview path is done.

5. **"A git worktree isn't a security sandbox — why have a command gate?"**
   > Agreed: we state explicitly in `SECURITY.md` and `WHY_WAYLODE.md` that a worktree is not an OS sandbox. Manvi's 8-status command gate and `HostScope` checkout fences catch accidental cross-checkout writes (`sed -i`, `tee`, `rm`, `mv`), Signal Guard stops agents from killing Waylode, desktop-only `.git` inode-bound trust stops untrusted repos from running hooks, and CAS pre-op snapshots (`refs/gitpulse/ops/`) make allowed git mutations reversible.

6. **"Why not Jujutsu (`jj`) or GitButler?"**
   > Both are awesome in their lanes: `jj` eliminates `.git/index.lock` contention with working-copy-as-a-commit and conflict objects (though `jj workspace add` still materializes full trees and cold build dirs), and GitButler multiplexes virtual branches in one checkout (which collides when parallel agents run incompatible builds/tests or edit the same file). Waylode keeps 100% compatibility with standard Git remotes and adds a stacked AST graph, cross-vendor A2A, and a host-load scheduler on top of standard `git worktree` + pure-ODB `git merge-tree` / `git replay`.

7. **"Why the name 'Waylode (Whale)'? Is it related to Docker?"**
   > No relation to Docker — **Waylode** is the sole official product name and uses a Cobalt Way-Arc mark. "Whale" is simply a casual spoken nickname (easier to say out loud than "Waylode"), with light secondary motif names for three surfaces: *Whale Sonic* (DevMap Code Graph), *Whale Song* (A2A Peer Bus), and *Whale Pod* (Fleet & Agents Tree).

8. **"Why release `0.2.0` if Linux and Windows aren't tested yet?"**
   > We restarted versioning at `0.x` specifically to hold `1.0.0` until macOS, Linux, and Windows all have recorded test passes. Right now only macOS is tested; CI builds Linux and Windows artifacts, and anyone on Linux/Windows can preview the real frontend in the browser demo (`https://waylode.vbcr.dev/waylode-app/index.html`) while platform qualification catches up.

---

## Part 2: Technical Engineering Essay Draft

# Why 10 git worktrees cost 1.8 MB of disk: inside Waylode's APFS CoW caches, stacked DevMap graphs, pure-ODB merge train, and Load & Agent Scheduler

Running one coding agent in one terminal feels magical. Running eight across three repositories turns your laptop into a slow, conflicted merge queue.

Traditional Git workflows assume humans rarely spin up ten checkouts in five seconds, compile all ten simultaneously, and refactor interdependent call-graph neighbors without talking. When parallel coding agents do exactly that, naive `git worktree` setups hit five concrete failure modes:

1. **Working-tree and build-cache multiplication:** Cold Rust `target/` and `node_modules/` directories multiply linearly across worktrees.
2. **Code-graph amnesia vs. SQLite corruption:** Re-indexing every worktree burns CPU and disk; hardlinking a mutable `.sqlite` file corrupts WAL/SHM state on the first write.
3. **`.cargo-lock` contention:** Copying `target/` while another build is running races half-written `.rmeta`/`.rlib` outputs, forcing fallback to a cold build.
4. **Silent semantic collisions:** Agent A changes a function signature in `auth.rs` while Agent B adds a caller in `handler.rs`. Git sees zero textual conflict; compilation breaks on integration.
5. **Merge babysitting & CPU/RAM meltdowns:** Six parallel builds beachball the machine, and landing ten finished branches sequentially in working trees is pure busywork.

Here is how **Waylode** (Rust/Tauri 2 + Svelte 5) solves these in a local-first workspace without FUSE kernel extensions or cloud servers.

---

### 1. APFS `clonefile` CoW Caches & `--cone` Sparse Worktrees (`1.8 MB` vs `26.7 GB`)

When Waylode creates a worktree (`src-tauri/src/engine/worktree.rs`, `cow_clone.rs`), it avoids copying build artifacts byte-for-byte:

- **DevMap-guided `--cone` sparse checkouts:** Given an agent's target files, `expand_sparse_cone_with_devmap` queries the anchor's DevMap `files` and `file_deps` tables for 1-hop inbound/outbound dependencies and configures `git sparse-checkout set --cone <dirs...>`, materializing only the needed directory closure.
- **Bounded Copy-on-Write clones:** Dependency directories (`node_modules`, `target`, `.venv`) inside materialized cones are cloned using `clonefile(2)` on macOS APFS (or `FICLONE` on Linux Btrfs/XFS), bounded by `CowCaps` (`MAX_COW_DEPTH = 64`, `MAX_COW_ENTRIES = 1,000,000`, `MAX_COW_BYTES = 8 GiB`), a 10 GiB free-disk floor, and active-lock skipping so an in-flight `.cargo-lock` build is never cloned mid-write.
- **Measured footprint:** On Waylode's own Rust repository (`docs/REPOSITORY_HYGIENE.md:298-299`), a CoW-cloned `target/` directory held **`1.8 MB` of private bytes** against **`66 GB` logical** — compared to **`26.7 GB`** for a cold worktree build.
- **Lock-free `.cargo-lock` fallback (`waylode-rustc` CLI):** For CLI users who hit active `.cargo-lock` contention, the standalone `waylode-worktree` package includes an opt-in `RUSTC_WRAPPER=waylode-rustc` two-stage content-addressed compiler cache (Stage 1 normalized flags + `--extern` Blake3 digests; Stage 2 `.d` dep-info + `# env-dep:` verification + `clonefile`/`FICLONE` reflink into `--out-dir`). *(The desktop app itself does not set `RUSTC_WRAPPER`.)*

---

### 2. Stacked Zero-Copy Code Graphs (`StackedStore` · *Whale Sonic*)

Agents shouldn't fly blind in a fresh worktree, nor corrupt a shared SQLite database via hardlinks.

Waylode links DevMap in-process via canonical **`StackedStore`** (`src-tauri/src/codeintel/worktree_overlay.rs`):

1. **Sealed base snapshot:** The anchor repository seals a read-only (`0444`) `base.sqlite` and memory-mapped CSR graph (`base.sqlite.csr`) under `<common_git_dir>/devmap/bases/gen-<G>-<head12>-<src8>/`.
2. **Verified lease:** Each worktree receives a lightweight `stack_lease.json` pinned to `generation_id`, `head_sha`, and `source_repo_root` (earlier legacy pointer/overlay prototypes are retired and actively refused by `refuse_legacy_base_store_ref`).
3. **Lazy Tree-sitter `delta.sqlite` overlays:** When an agent edits, adds, or deletes files, `sync_worktree_overlay` diffs the worktree against the lease's base `HEAD` (bounded by `MAX_OVERLAY_FILE_BYTES = 8 MiB` and `MAX_OVERLAY_DIRTY_FILES = 10_000`) and extracts Tree-sitter declarations, call edges, Blake3 hashes, and tombstones into a lazy per-worktree `delta.sqlite`. Reads follow a strict **zero write-on-read** invariant; unchanged files use zero per-worktree graph storage.

Over `waylode-mcp` (83 tools: `72 waylode_*` + `11 devmap_*`), agents and humans query the exact same graph:
- **Layered blast radius** (`impact_layered` / `devmap_impact`) with explicit `unattributed`-line honesty for imports or top-level edits.
- **Backward regression suspects** (`waylode_codeintel_suspects`): graph-first outbound walk from a symptom symbol combined with line-level blame.
- **Confidence-tiered dead symbols** (`0.9` act-on vs `0.4` unconfirmed) and **affected tests** driving scoped `CI:local` (failing closed to the full suite when index freshness degrades).

---

### 3. Cross-Vendor A2A & 3-Layer Collision Radar (*Whale Song* & *Whale Pod*)

Isolation by branch is not coordination. Waylode discovers live sessions it didn't even launch (`claude`, `codex`, `antigravity`, `devcouncil`, `manvi`), tracks them in the **Agents** plane (`⌘⇧A`), and exposes two coordination layers under `<git-common-dir>/gitpulse/lanes/`:

- **3-Layer Collision Radar (`scan_parallel_agent_radar` / `waylode_worktree_radar`):**
  1. *Layer 1 — Declared & observed claims:* `AgentLaneClaim` file and symbol locks (`waylode_worktree_claim` / `_release`).
  2. *Layer 2 — 1-hop CSR semantic overlap:* flags edits touching the same CSR node or 1-hop caller/callee neighbor across worktrees.
  3. *Layer 3 — ODB `git merge-tree` prediction:* checks actual object-database mergeability in quarantine (25s ODB budget) with explicit `unscanned` / `truncated` disclosure.
  A `PreToolUse` hook enforces the collision guard before edits land.
- **Cross-Vendor A2A Bus (*Whale Song*):** Because Claude Code Agent Teams stays Claude-only, Waylode provides a `0600`-flocked cross-vendor peer mailbox (`waylode_agent_register`, `_peers`, `_send` with 16 KiB limit & hop budgets, `_inbox`, `_wait` with bounded kqueue waits up to 45s), structured asks (`waylode_inbox_post`, `_read`, `_withdraw`), lane messages, and **Send to agent** (`waylode-hook deliver`).

---

### 4. Pure-ODB Merge Train, Conflict Proposals & `git replay` Stacks

When eight agents finish in parallel, checking out each branch to merge and test it locally thrashes working trees. Waylode moves landing into Git's object database:

- **AIMD Batched Land Queue (`src-tauri/src/engine/land_queue.rs`):** Collects worktree landing requests over a `10 ms` window with AIMD batch sizing (up to 50, hard cap 100, `500 ms` target latency) and cross-process SQLite WAL FIFO tickets (`land_tickets.sqlite`). It merges trees in a single `ObjectQuarantine` `git merge-tree --stdin` stream, verifies the merged tree in a pooled CoW scratch worktree (`verify_in_scratch`) with green-ref hooks, and advances the target ref atomically.
- **Pure-ODB Conflict Proposals (`refs/gitpulse/proposals/`):** Unclean merges don't leave broken conflict markers on disk; `land_proposals.rs` persists conflict proposals as Git ODB refs (`ProposalSweeper` + `decide_land` safety gate) that can be resolved cleanly in the 3-way conflict editor.
- **`git replay` Stack Restacking & Fast Commit Graph:** Stacked branches restack parent-before-child in the ODB via `git replay` with a disjoint-dirty fast path and rollback, rendered beside a Rust topological lane solver (`~41 ms` lane solve and `~58 ms` assembly on 100,000 synthetic commits under loaded-host benchmarking in `docs/PERFORMANCE.md:1384,1396`).

---

### 5. Load & Agent Scheduler + Safety Boundaries

Parallelism fails when every agent launches a compiler at once:

- **Host-Load Governor (`src-tauri/src/sysload/`):** Admits, queues, or sheds new agent launches strictly on memory pressure (with a human **Admit anyway** override), issues **build slot leases** with live queue position shown on the terminal pill, offers one-click **idle session parking**, isolates background spawns under macOS `PRIO_DARWIN_PROCESS` background QoS, gates `git` spawns through a shared rate limiter, and surfaces live CPU/GPU/memory/thermal/storage telemetry.
- **Manvi 8-Status Gate & Reversible Git Ops:** Shell commands pass Manvi's 8-status gate (*Allowed*, *Demoted*, *Granted*, *Widened*, *Degraded*, *Warned*, *Blocked*, *Unchecked*) with `HostScope` checkout fences, desktop-only `.git` path/inode/birth-time trust, `dc-redact` secret scanning on commits Waylode makes, CAS pre-op undo snapshots (`refs/gitpulse/ops/`), opt-in Turn Checkpoints (`refs/gitpulse/turns/`), and a durable WAL provenance ledger.

---

### Try it or inspect the code

- **Live Browser Demo (no install, works on Linux & Windows too):** [waylode.vbcr.dev/waylode-app/index.html](https://waylode.vbcr.dev/waylode-app/index.html)
- **Website & Docs:** [waylode.vbcr.dev](https://waylode.vbcr.dev/)
- **Source & macOS `v0.2.0-beta.1` (`MIT OR Apache-2.0`):** [github.com/bharathvbcr/GitPulse](https://github.com/bharathvbcr/GitPulse)
