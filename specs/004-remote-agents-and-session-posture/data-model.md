# Data Model: 004 - Remote Agents From The Dock & Session Posture

## SessionIdentity (minted once at spawn, immutable)

`spawn_at_with_hints` mints it, and `register_session` binds it to the session token. It is shared with the isolation lane; the schema is `contracts/session-identity.schema.json`.

| Field | Type | Notes |
| --- | --- | --- |
| `session_id` | string | |
| `launcher` | `claude \| agy \| codex \| manvi \| grok \| shell` | The logical launcher, resolved once in `SpawnHints`. Never derived from the spawned program's stem. |
| `placement` | `Local` or `Ssh{runner_id, host_alias, resolved_target_hash, host_key_set, remote_dir, workspace: Open \| Snapshot, tmux_session, runner_session_id?}` | `resolved_target_hash` covers the `ssh -G` subset: hostname, port, user, proxyjump, proxycommand, hostkeyalias. |
| `isolation` | `None` or `OsSandbox{engine: Seatbelt \| BwrapLandlock, profile_id}` or `Container{runtime: DockerApi \| AppleContainer, image_digest, disposable}` | Evidence comes from the isolation lane. |
| `egress` | `Open` or `Proxied{policy_id}` | Evidence comes from the isolation lane. |
| `gate` | `None \| Advisory \| Enforced` | `Enforced` = fails closed and cannot be removed by the agent's uid; only on Waylode-provisioned VMs with root-owned managed settings. Local Claude = `Advisory`. Local agy = `None`. A remote user host is at most `Advisory`. |
| `provider_sandbox` | `None \| Codex \| ClaudeSrt \| AgySandbox` | Reported by the provider. It unlocks nothing. |
| `minted_at` | ms | |

## SessionObserved (may only weaken over the session's life)

| Field | Type |
| --- | --- |
| `gate_state` | `Live \| Lost` |
| `connection` | `Connected \| Reconnecting \| Detached \| Ended` (Ssh placement only) |

## Rules

1. **Monotonic children.**
   - Agent-spawned children inherit `placement` exactly.
   - `isolation` and `egress` may only narrow, and `gate` cannot improve.
   - A human never widens a live session; widening means minting a new one.
2. **Evidence or the weaker value.** A check that could not run is recorded as the weaker value, never as a pass.
3. **Persistence.**
   - Identity is written to `terminal/session_ledger.rs`.
   - Rows with non-Local placement or non-None isolation are written as `v: 2`. Builds older than this spec refuse them per row, preserve them, and never evict them.
   - Nothing goes into DevCouncil `work_runs`.
4. **One display source.**
   - The badge appears when `gate = None`, when placement is not Local, or when `gate_state = Lost`.
   - Local Claude gets no new badge.

## Permission-mode table (owner: `src-tauri/src/workbench/terminal_command.rs`; gains a placement input)

| mode | Local | Ssh user host (claude, agy, Mavi) | Ssh + Container{disposable} |
| --- | --- | --- | --- |
| inspect, ask, edit | today's `policy()` | allow, approved folder only | allow |
| auto_review, preapproved | today's `policy()` | refuse | refuse in this version |
| bypass | today's `policy()` (ack) | refuse | refuse in this version |

**Tier 3 bypass (later).** It needs all five, each evidenced:

- a snapshot workspace (no real checkout, no `<git-common-dir>`)
- no host credentials
- egress `Proxied`
- a runtime-confirmed disposable container
- a typed acknowledgement

**Gate lost (remote, once the gate exists):** hold about 30 s, then deny Bash, Write and Edit with "Mac unreachable". No cached policy.

## RemoteApproval (Mac-side only; separate kind beside repository trust)

| Field | Notes |
| --- | --- |
| `runner_id` | |
| `host_key_set` | Pinned in the single host-key store (the runner's). Mavi migrates to it. |
| `resolved_target_hash` | As above. |
| `remote_path` | Canonical. |
| `tier` | `host` (plain shell only) or `folder` (agents in inspect/ask/edit). |
| `remote_inode`, `remote_birth_ns` | Change detector only. A mismatch re-asks. |
| `last_used_at` | Expires after 90 days unused. |

Granted only by a human in the Mac UI, through IPC with a native confirm. It is invalidated by any host-key change, any target change, a revoke or expiry.

## Insights facet

```
collisions.remote_unobserved = { sessions, hosts: [{ host, sessions, launchers, gate, edits_observed: false }] }
collisions.coverage = "local_only"      // ok stays true
waylode_sessions rows: remote?          // state "unknown", state_source "none"
```

## Runner wire identifiers (renamed to Waylode names, then frozen in `runner::wire`)

| What | Where it lives |
| --- | --- |
| tmux socket (`-L gitpulse`) | remote host |
| session name `gp-<sid>` | remote host |
| `~/.gitpulse-runner/{mirrors,worktrees,sessions}` | remote host |
| `refs/heads/gitpulse/<sid>`, `refs/gitpulse/{in,out}/<sid>` | remote mirror |
| snapshot commit identity | remote mirror |
| `gp-collect.XXXXXX` | remote host |
| `GITPULSE-PROBE-BEGIN v1` | probe output |
| `~/.gitpulse-ssh` | local |
| `refs/gitpulse/{runner,quarantine,known}/…` | local |

The module carries a wire version integer and a contract test. The rename guard lists these as frozen.
