# Waylode threat model

What an attacker can reach in Waylode, what stands in the way, and what each
control rests on. [SECURITY.md](../SECURITY.md) is the detailed policy and lists
the accepted limits; this page is the map a review starts from. Update it in the
change that adds, moves or removes a trust boundary.

This page describes the design. It does not list open findings: those are
tracked privately until a fix ships (see [Findings](#findings)). The hosted
Waylode Labs services are modelled in the private Labs repository.

Last full review of the surfaces below: 2026-12-30, by reading source on Linux.
What that review did not run is under [Not yet verified](#not-yet-verified).

## What is protected

1. **The user's account on this computer.** Code that runs as the user can do
   everything else on this list.
2. **The decisions a person made:** which repositories are trusted, what an
   agent may do, which hosts are approved.
3. **Credentials:** forge and tracker tokens, model provider keys, SSH and
   signing keys, and secrets that pass through terminals and logs.
4. **Source code and history,** private repositories included.
5. **The update path,** because it reaches every install at once.

## Who the attackers are

| Attacker | Controls | Does not control |
| --- | --- | --- |
| Repository author | Every byte of a repository or folder the user opens, Git metadata included when it arrives as an archive, share or synced folder | The user's account, the trust store |
| Text author | Issue, pull request, review, CI log and commit text | Repository files on disk |
| Web page | A page in a Browser session | Waylode's own webview |
| Misled agent | Commands and messages an agent sends after reading hostile text | The person's approvals |
| Network position | Cleartext traffic, DNS, a mirror or proxy | TLS keys, signing keys |
| Another local user | Shared and world-writable directories | This user's files |
| Contributor | A pull request from a fork | Repository secrets, release approval |

Out of scope: a process already running as the same user, and a machine whose
operating system is compromised.

## Surfaces, by blast radius

### 1. The app's own trust boundaries

**Boundary:** the main webview can call every granted command, terminals
included. Script running there is equivalent to the user, so the content
security policy and output encoding are the real boundary, and the command
grants are the second one.

| Entry point | Control |
| --- | --- |
| IPC commands | `src-tauri/capabilities/*.json`; `src-tauri/tests/acl_contract.rs` holds the main window's grants equal to the registered commands, and the status popover to its own short list |
| Script in the page | CSP `script-src 'self'`, no `object-src`, no `base-uri` (`src-tauri/tauri.conf.json`) |
| Repository Markdown | Raw HTML escaped, active URL schemes refused, remote pictures withheld, links handled by the app |
| Repository HTML and SVG | HTML in a sandboxed frame without scripts; SVG as an image |
| Navigation | The app's webview stays on its own origin |
| Browser sessions | A plain web view with no IPC bridge, separate storage and no new windows; user sessions default to `Reach::AnySite` (`http`, `https`, `about:blank`, plus `about:srcdoc`, `blob:` and `data:` frames) with opt-in `Reach::LocalOnly` in Settings, while agent-initiated URLs stay restricted to loopback via `check_agent_url` (`src-tauri/src/browser/policy.rs`, `src-tauri/src/browser/mod.rs`) |
| File paths | Repository-relative joins that refuse `..`, absolute paths, Git metadata and links that leave the repository (`src-tauri/src/engine/git_cli.rs`) |
| Binary and archive viewers | Listing-only inspection with no extraction, traversal flagging, and bounded entry and inflation limits (`src-tauri/crates/waylode-explorer/src/formats/archive.rs`, `src-tauri/src/asset/archive.rs`) |
| VS Code extension themes | Declarative `.vsix` parsing without extraction or execution, SHA-256 consent binding, fail-closed approval loading, and safe-mode disablement (`src-tauri/src/vscode_ext/mod.rs`, `src-tauri/crates/waylode-explorer/src/vscode/`) |
| Organization policy | Admin-owned OS paths, symlink rejection, fail-closed `PolicyLoadOutcome::Rejected` handling, and closed `LOCKABLE` table enforcement (`src-tauri/src/enterprise_policy.rs`, `src-tauri/src/enterprise_policy/locks.rs`) |

### 2. Repositories and agents

**Boundary:** a repository runs nothing until a person approves it. The
exception is an *inert* repository, whose own Git setup names no program; it is
admitted to Git and read tools only.

| Entry point | Control |
| --- | --- |
| Git configuration, hooks, filters, submodules | `src-tauri/src/repository_trust.rs` and its `inert` allowlist, asked before Git starts |
| Every Git process | One constructor that pins configuration and removes inherited `GIT_*` variables |
| Every other process | `src-tauri/src/procguard`; raw spawns are refused by lint |
| `waylode-mcp` | The same trust gate; it can never grant trust |
| Agent shell commands | The harness gate reads the command line. It is not a sandbox; isolation is opted into separately |
| Messages between agents | Rendered as quoted data with control characters removed, and marked when no person wrote them |
| Mavi delegation | Parent-mode bounds, `DelegateConsent`, worktree isolation, wake and message limits, and custom ACP review refusal (`src-tauri/src/mavi/delegate.rs`) |
| Codex and ACP threads | Host-owned permission mode mapping, explicit bypass acknowledgement, `procguard` spawning, bounded NDJSON frames, and fail-closed permission timeouts (`src-tauri/src/mavi/codex.rs`, `src-tauri/src/acp/mod.rs`) |
| Remote runners over SSH | Validated destinations, quoting, strict host keys |
| Local sockets | Peer user checked; no socket where that check is unavailable |

### 3. Secrets and privacy

**Boundary:** a credential stays in the operating system's store or in a
private file or descriptor a headless host is given, and is redacted before text
is written or sent.

| Entry point | Control |
| --- | --- |
| Storage | Keychain, Secret Service or DPAPI; headless files must be mode 0400 or 0600 |
| Logs, ledger, crash report, diagnostics, replay bundle | The shared redactor (`src-tauri/vendored/dc-redact`) and the contextual layer over it (`src-tauri/src/ledger/redact.rs`) |
| Terminal transcripts | Redacted as a stream, then sealed |
| Index of saved agent conversations | Off by default and checked in the host; one repository at a time; redacted; a file of mode 0600 that is deleted when the setting is turned off in Settings (an edit of `tools.json` by hand leaves it, unread, until **Delete index**) (`src-tauri/src/mavi/transcript_index.rs`) |
| Interface log and copied report | `src/lib/diagnostics/diagnostics.ts` |
| Forge and tracker requests | HTTPS only, no redirects, bounded bodies |
| Child processes | Sandboxed terminals lose inherited variables with credential names |

Redaction recognises known shapes. It lowers the cost of a mistake and is not a
guarantee that a log is safe to publish.

### 4. Network services and pairing

Waylode Primary runs no server and opens no relay connection by default.

| Entry point | Control |
| --- | --- |
| Remote control frames | Noise IK, a replay window, and Ed25519-signed requests |
| Approvals and steering | Signatures bound to the device, host, request and content |
| Cleartext | Refused except on loopback |

### 5. Supply chain and updates

| Entry point | Control |
| --- | --- |
| Update manifest | Minisign keys built into the app; a placeholder key is refused; signed metadata binds version, channel, platform and digest |
| Downgrade | Refused (`src-tauri/src/desktop/updater.rs`) |
| Update payload | Digest and signature checked before it is written |
| Headless suite | Sigstore identity bound to the tag; a missing verifier fails |
| Portable bundles | Zero-Git-spawn ID reads, sanitized `PATH` resolution, SHA-256 verification, suite signature checks, and exclusion of secrets and hooks (`src-tauri/src/portable_repo_id.rs`, `scripts/cloud/portable.sh`) |
| Companion tools | A built-in pin or a signed manifest (`src-tauri/src/tool_install/release.rs`) |
| Workflows | Actions pinned to commits, read-only by default; signing secrets only in the `release-signing` environment |
| Dependencies | `cargo deny`, `bun audit`, dependency review; unknown registries and Git sources refused |
| Vendored crates | Hashes in a manifest in this repository. That catches accidental edits, not a pull request that changes both |

Channel manifests carry no expiry, so whoever controls where they are hosted can
hold an install on an old version, but cannot give it a forged one.

## Rules a change must keep

- **Judge what will be used.** A check on a file, directory or command must be
  about the same object the program then acts on.
- **Fail closed.** A check that cannot run, read or parse its input reports a
  failure, never a pass.
- **One owner.** Fix a class of defect where the decision is made, not at each
  caller.
- **Content is data.** Text from a repository, forge, terminal or agent never
  becomes an instruction or an approval.
- **State the impact.** A change that widens access, or touches authentication,
  cryptography, rate limits or billing, says so and waits for the owner.

## Findings

- Report privately, as [SECURITY.md](../SECURITY.md#2-reporting-a-vulnerability)
  describes. Findings from internal review are kept in draft security advisories.
- A finding records the reproduction, the severity with its reason, and the file
  and line.
- A fix comes with a test that fails without it.
- Public issues, pull requests and commit messages carry no exploit detail
  before a release has the fix.

## Not yet verified

- Windows, WebView2 and macOS WebKit behaviour: reasoned from source only.
- GitHub settings: branch protection, required checks and environment rules.
- Vendored crates against their upstream sources.
- App store and over-the-air updates of the mobile app.
