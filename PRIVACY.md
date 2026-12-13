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
| **Referral Installation Confirmation** | **Off** by default (planned contract; no sender wired yet; explicit user action only; never runs in the background or on startup) | Fixed build-time HTTPS referral confirmation endpoint (no relay socket) | Only four allowlisted payload fields: `ref_code`, single-use `ephemeral_pub_key`, detached `signature`, and coarse `MAJOR.MINOR.PATCH` `app_version` (plus standard HTTPS transport metadata: sender IP & request timing observed by the endpoint) | Requires explicit user opt-in and no sign-in or cloud account; wire payload fields carry zero PII, email addresses, usernames, repository paths or hashes, hardware IDs, or credentials; wire allowlist enforced by `specs/003-primary-and-labs-editions/contracts/referral-signal.schema.json` and `scripts/referral-privacy-contract.test.ts` |
| **Built-In AI Assist / Manvi** | Loopback by default | `127.0.0.1` / `::1` or your configured Manvi/LLM provider | Prompts/snippets explicitly routed to that provider | Credential-shaped strings redacted (`dc-redact`); AI models and the MANVI sidecar have zero access to user terminal PTYs or vaults |
| **Markdown README Images** | When viewing Markdown | HTTPS image URLs inside rendered Markdown (`img-src https:`) | Standard HTTP image GET (viewer IP & request time to image host) | Rendered `<img>` tags enforce `referrerpolicy="no-referrer"`; plain `http://` images are blocked |
| **Remote Control / Mobile Tunnel** | **Off** unless user pairs/connects | User-configured relay (`https://`/`wss://` on non-loopback) | End-to-end encrypted (`Noise_IK_25519_ChaChaPoly_SHA256`, `GPTF` v1) frames + Ed25519 device request headers | Relay sees only opaque ciphertext and routing headers (`X-GitPulse-Device`, timestamp, nonce, signature); cleartext HTTP/WS rejected off loopback |
| **Optional Browser Pane (macOS)** | User action / trusted MCP | Loopback dev servers only (`localhost`, `127.0.0.0/8`, `::1`) | Local web app traffic only | Dedicated `wry` webview with no Tauri IPC bridge and non-persistent storage |
| **Crash Report (after a crash)** | **On** (Settings → Offer to report crashes); sends nothing by itself | Nothing until you press a button. **Open in browser** opens the project's new-issue page (`github.com/bharathvbcr/GitPulse`); **Post with my GitHub account** runs your own `gh` against that same fixed repository | Only the text shown in the dialog, which you can edit first: the panic message, its source location, a trimmed backtrace, version, channel, OS and architecture, and, only if you tick the box, up to 200 redacted recent log lines; the build id and two lines (a crash signature and a report id) that let duplicates be found | The next launch after a crash shows the report locally. Secrets are redacted and your home folder shown as `~` before you see it. Open in browser also puts the full report on your clipboard to paste. Posting shows the exact title and body first, names the GitHub account that will post and lists any existing issue for the same crash (read-only `gh` lookups), and needs a second click. A diagnostics bundle you choose to save stays on disk until you attach it yourself. Waylode never holds or uses a token of its own, and the destination is fixed in the build. **Don't send** and **Don't ask again for this crash** keep it local |
| **Diagnostics Copy (**Open Diagnostics**)** | Manual copy/paste only | None (copied to your clipboard) | Version, OS platform, recent log lines | Prompts you to inspect logs (which may contain local repo paths) before pasting anywhere |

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
