# Waylode Specifications

7-layer DevCouncil specifications for **Waylode** (this repository), paired with the cross-repo master ownership contract in `DevCouncil/specs/003-stack-boundaries-and-non-overlap` ([cross-repo master spec](https://github.com/bharathvbcr/DevCouncil/blob/main/specs/003-stack-boundaries-and-non-overlap/spec.md)).

| Spec | Scope | Canonical Owner | Status |
| --- | --- | --- | --- |
| [001 - Local-First ADE, Git Client & Worktree Orchestration](001-local-first-ade-and-worktrees/spec.md) | 5-view/11-section UI, Cobalt Way-Arc brand & presets, Git sandbox, zero-copy worktrees & radar, `waylode-ptyd` protocol 5, Manvi threads, `waylode-mcp` (66 tools), load governor & leases | Waylode | Implemented (`5fcea3dbc`) with tracked doc/harness follow-ups |
| [002 - Host Integration & Cross-Repo Seams](002-host-integration-and-cross-repo-seams/spec.md) | `src-tauri/vendored/` read-side crates, 11-tool `devmap_*` parity, `manvi serve` sidecar, `agent_connect` / `agy_plugin` vs `devmap integrate` audit, `waylode-hook`, `parse_git_version`, `check-schema-parity.mjs`, read-only `contracts/` | Waylode (cross-repo coordinated) | Active seams implemented; host-registration overlap closure tracked |
| [003 - Primary (Free) & Labs Editions](003-primary-and-labs-editions/spec.md) | Edition boundary contract, `Tier` / `RelayCapability` gates, Primary offline guarantee, crypto-audit gate, Enterprise policy-bundle verification, and the Primary rule that local and bring-your-own-key features (SSH and cloud runners, multi-forge clients, solo spend tracking) never require sign-in or payment | Waylode (hosted relay is private and unverified here) | Gates implemented; contract-to-code parity test open |
| [004 - Remote Agents From The Dock & Session Posture](004-remote-agents-and-session-posture/spec.md) | Dock "Run on…" for Claude/agy over SSH, `SessionIdentity`/`SessionObserved` posture (shared with the isolation lane), remote Approved host/folder, remote mode refusal, single `runner::ssh` owner, OSC 52/7 trust class, `waylode-gate-proxy`, headless toolchain | Waylode (isolation evidence: Antigravity isolation lane) | Specified 2026-11-28; 17 of 58 tasks on main (T-01, T-02, T-03, T-04, T-05, T-06, T-21, T-25, T-26, T-30, T-36, T-41, T-49, T-52, T-53, T-56, T-57); the SSH runner backend (`src-tauri/src/runner/`, `commands/runners.rs`), the Runners panel and the Mac sign-in land with the Primary train (`remote/p7b-audit-fixes`), and their tasks stay open until re-audited against that landing; the dock "Run on…" (T-19, with `start_tick` not started from app setup, T-12) is not built |
| [005 - Feature Enablement, Finer Visibility & Mods](005-feature-enablement-and-mods/spec.md) | Rust-owned `features` block in `tools.json`, view/section/background disable with every door closed, `waylode_status.features`, Settings → Features; finer visibility and presets; tiered mods (declarative `waylode-mod/1`, sandboxed panels) | Waylode | Specified 2026-11-28; Phase 1 lane `feat/feature-enablement` started |
| [006 - Agent Identity, Jobs & Cross-Host Messaging](006-agent-identity-and-cross-host-messaging/spec.md) | Callsigns, roles and job ids on peers, messages and handoffs; `role:` and `job:` groups; packets carried between two clones with `wl a2a`; change briefs on messages; coordination and remote-tracking branches in the insights tools | Waylode | Phases 1 to 6 implemented 2026-12-29; open: a network carrier (needs a decision), lane claims across process namespaces, a runner's insights over SSH, and a published Linux suite |
| [007 - Causal Trace & Safe Handoffs](007-causal-trace-and-safe-handoffs/spec.md) | What each agent step ran on and what caused it, a failure analyzer with replay outcomes, a wait graph with deadlock detection, bounded handoff authority, statements with taint, and read-only stuck-agent detection | Waylode | In progress for 0.2.0-beta.3 |

## Related Architecture & Contracts

- [Waylode philosophy](../docs/PHILOSOPHY.md)
- [Documentation index](../docs/README.md)
- [Module integration](../docs/MODULE_INTEGRATION.md)
- [Contracts overview](../contracts/README.md)
- Master cross-repo boundary spec (sibling DevCouncil repository): `DevCouncil/specs/003-stack-boundaries-and-non-overlap/contracts/ownership-matrix.json`
- [Cross-repo drift audit & 4-lane work split](../../DevCouncil/specs/003-stack-boundaries-and-non-overlap/WORK_SPLIT_AND_DRIFT_AUDIT.md) (sibling DevCouncil repo)
- [Executable stack-boundary gate](../../DevCouncil/scripts/check-stack-boundaries.mjs) (`--lanes`, `--route <repo>:<path>`)

## Validation

Run from the repository root:

```sh
devcouncil spec validate 001 --strict --project-root "$PWD"
devcouncil spec validate 002 --strict --project-root "$PWD"
devcouncil spec validate 003 --strict --project-root "$PWD"
node ../DevCouncil/scripts/check-stack-boundaries.mjs --lanes
```

All specs at once (needs the `devcouncil` binary on `PATH`; it is deliberately not part of `bun run check` or GitHub Actions, because CI runners do not have it):

```sh
bun run check:specs
```
