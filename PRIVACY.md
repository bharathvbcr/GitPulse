# Waylode Privacy Notice & Data Flows

**Scope:** Waylode Primary (`main`, dual-licensed `MIT OR Apache-2.0`), including the Waylode Desktop application (`src-tauri`), local helper binaries (`waylode-mcp`, `waylode-hook`, `waylode-ptyd`, `waylode-worktree`), and the mobile companion (`apps/mobile`). For the opt-in remote team/cloud capabilities in Waylode Labs, see the Labs branch documentation (`docs/LABS.md`) and the separate `gitpulse-relay` server repository (`PRIVACY.md`).

**Core commitment:** **Waylode is local-first and needs no account; no analytics dependency is added (no PostHog, Sentry or other analytics package in `Cargo.toml` or `package.json`), and a full network audit is pending.** Your source code, Git history, diffs, worktrees, terminal output, DevMap code indexes, and local task boards reside on your own hardware; Waylode operates no analytics or telemetry server to send them to. The network is used for git remotes, GitHub, release checks you turn on, tool downloads and the providers you configure.

---

## 1. Network Egress & Data Flow Summary

These are the paths known to use the network, each started by something you do or turn on. Until the full network audit is done, this table is an inventory of the known paths, not a guarantee that no other path exists:

| Feature / Path | Default State | Destination | Data Leaving Your Device | Safeguards |
| --- | --- | --- | --- | --- |
| **Core ADE, Git, DevMap, Terminal (`waylode-ptyd`)** | Always local | None (loopback / OS IPC only) | None | Peer-UID checked Unix sockets (`0700`/`0600`), explicit **Trust and Open** repository gate |
| **Git Remotes & `gh` CLI** | User action / repo open (`gh` alerts) | Configured Git remote / GitHub (`api.github.com`) | Git objects or repo owner/name via your existing `git`/`gh` credentials | Waylode never extracts, copies, or stores your GitHub PAT or SSH keys |
| **Release Update Check** | **Off** by default (Settings → Updates) | GitHub (`git ls-remote` on public tags) | None (read-only tag fetch) | No user tokens, repository paths, or hardware telemetry are ever sent |
| **Built-In AI Assist / Manvi** | Loopback by default | `127.0.0.1` / `::1` or your configured Manvi/LLM provider | Prompts/snippets explicitly routed to that provider | Credential-shaped strings redacted (`dc-redact`); AI models and the MANVI sidecar have zero access to user terminal PTYs or vaults |
| **Markdown README Images** | When viewing Markdown | HTTPS image URLs inside rendered Markdown (`img-src https:`) | Standard HTTP image GET (viewer IP & request time to image host) | Rendered `<img>` tags enforce `referrerpolicy="no-referrer"`; plain `http://` images are blocked |
| **Remote Control / Mobile Tunnel** | **Off** unless user pairs/connects | User-configured relay (`https://`/`wss://` on non-loopback) | End-to-end encrypted (`Noise_IK_25519_ChaChaPoly_SHA256`, `GPTF` v1) frames + Ed25519 device request headers | Relay sees only opaque ciphertext and routing headers (`X-GitPulse-Device`, timestamp, nonce, signature); cleartext HTTP/WS rejected off loopback |
| **Optional Browser Pane (macOS)** | User action / trusted MCP | Loopback dev servers only (`localhost`, `127.0.0.0/8`, `::1`) | Local web app traffic only | Dedicated `wry` webview with no Tauri IPC bridge and non-persistent storage |
| **Crash Report (after a crash)** | **On** (Settings → Offer to report crashes); sends nothing by itself | Nothing until you press a button. In **Waylode Primary** (or when signed out), **Open in browser** opens the project's new-issue page (`github.com/bharathvbcr/GitPulse`) and **Post with my GitHub account** runs your own `gh` against that same fixed repository. In **Waylode Labs** when signed in, you can optionally choose **Submit privately via Relay** (`POST /v1/support/reports`) using your existing Labs Bearer session or Ed25519 device signature (no GitHub OAuth or `gh` credentials requested) | Only the text shown in the dialog, which you can edit first: the panic message, its source location, a trimmed backtrace, version, channel, OS and architecture, an opaque `support_id` (`sup_<24 hex>`), and, only if you tick the box, up to 200 redacted recent log lines; the build id and two lines (a crash signature and a report id) that let duplicates be found | The next launch after a crash shows the report locally. Secrets, email addresses (`[REDACTED_EMAIL]`), provider account IDs (`gh:`, `g:`, `oidc:` → `[REDACTED_ACCOUNT_ID]`), and your home folder (`~`) are redacted before you see it. Relay submissions enforce a 256 KiB payload limit, per-subject rate limits, and server-side PII/secret rejection (`422`), returning an opaque ticket reference without mirroring to public GitHub Issues. Waylode Primary stays 100% offline unless you explicitly open or post an issue. **Don't send** and **Don't ask again for this crash** keep it local |
| **Diagnostics Bundle & Copy (**Settings → Diagnostics**)** | Manual export only (100% offline on Primary) | None by default (copied to clipboard or saved as local JSON). Signed-in **Waylode Labs** users may optionally click **Submit to Support Relay** (`POST /v1/support/reports`) | Redacted diagnostics JSON (version, OS, sanitized logs, and opaque `support_id`); email addresses, secrets, and `gh:`/`g:`/`oidc:` account IDs are redacted before export or relay upload | Offline Copy JSON and Download make zero network calls; optional Labs relay upload requires explicit user click, authenticates with existing Labs session or Ed25519 device keys, enforces 256 KiB size and rate limits, and returns an opaque private ticket reference |

---

## 2. On-Device Secret & Key Storage

- **OS Credential Stores:** Long-lived secrets and cryptographic device keys stay inside platform-native secure storage where supported:
  - **macOS Desktop:** macOS Keychain.
  - **iOS Mobile (`apps/mobile`):** Secure Enclave non-exportable hardware P-256 keys (`kSecAttrAccessibleWhenUnlockedThisDeviceOnly` + `.biometryCurrentSet`) for approval/steering signatures; Ed25519/X25519 identity keys in App Group Keychain.
  - **Android Mobile (`apps/mobile`):** Android StrongBox / Keystore hardware-backed P-256 keys requiring biometric authentication; Keystore AES-256-GCM wrapped Ed25519/X25519 keys.
- **No Raw Private Keys Across JS Bridges:** Cryptographic signing, Noise `IK` handshakes, and canonical tool-input hashing execute inside native/Rust modules (`waylode-protocol`), with raw private key material zeroized after use.
- **No Lock-Screen Approvals:** Mobile notifications expose only **Deny** and **Deny & Stop**; approving requires unlocking the device, biometric authentication, and reviewing canonical action bytes natively.

---

## 3. Data Retention & User Control

- **Complete Local Control:** Repository trust grants, task databases (`.devcouncil/` / `.gitpulse/`), DevMap stores (`.devmap/`), and app settings live on your machine and can be deleted or revoked at any time via **Settings** or filesystem removal.
- **No Accounts Required on `main`:** Waylode Primary requires no sign-in, email address, or cloud account.
- **Third-Party Services You Connect:** When you connect Git remotes, `gh`, `firebase`, or your own LLM API keys/relay URL, your use of those endpoints is governed by those providers' respective privacy policies.

---

## 4. Related Documents

- [Telemetry Notice](TELEMETRY.md)
- [Security Model & Policy](docs/SECURITY.md)
- [Ecosystem Legal & Contribution Checklist](docs/LEGAL_CHECKLIST.md)
- [Third-Party Notices](NOTICE) · [Trademarks](TRADEMARKS.md)
