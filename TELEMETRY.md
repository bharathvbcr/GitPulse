# Waylode Telemetry Notice

**Waylode is local-first with no analytics dependency added: it builds in no product telemetry, usage analytics, behavioral tracking or automatic crash reporting. A full network audit is pending.**

This notice explains both what Waylode **never transmits** off your machine and what **local-only operational metrics** exist inside the UI so engineers and auditors inspecting the codebase have complete clarity.

---

## 1. No Analytics Dependency (Network Audit Pending)

- **No analytics or phone-home SDKs:** no PostHog, Sentry, Google Analytics, Mixpanel, OpenTelemetry collector, or ad/tracking SDK is declared in `src-tauri/Cargo.toml`, `package.json` or `apps/mobile/package.json`, which cover Waylode Desktop, its CLI helpers (`waylode-mcp`, `waylode-hook`, `waylode-ptyd`, `waylode-worktree`) and Mobile. The full network audit that would confirm no other path sends data is still pending.
- **No hidden CDN requests:** The desktop webview Content Security Policy (`default-src 'self'`; `script-src 'self'`) prohibits remote scripts and third-party trackers.
- **No Waylode collection server:** Waylode operates no server that receives hardware IDs, MAC addresses, repository names, file paths, or code metrics. Git remotes, GitHub and the providers you configure receive what those tools send, under their own policies.

---

## 2. Opt-In Release Check

- **Default:** **Off**.
- **When explicitly enabled in Settings → Updates:** Waylode runs `git ls-remote` at most once per day against the public GitHub release tags for `bharathvbcr/GitPulse` to check whether a newer tag exists.
- **Data sent:** None beyond a standard unauthenticated Git tag listing request. No user tokens, repository paths, or hardware telemetry are ever sent.
- **Verified in CI:** `scripts/update-privacy-contract.test.ts` verifies the opt-in release check contract against `docs/SECURITY.md`.

---

## 2a. User-Initiated Crash Report

- **Default:** the dialog is **on** (Settings → Offer to report crashes) but it is local: Waylode writes a small crash marker to its own log folder (`crash/`), and the next launch shows it to you. Nothing is sent automatically, so the "no automatic crash reporting" statement above stays true.
- **What the marker holds:** the panic message, source location, a trimmed backtrace, the version, channel, OS, architecture and build id (short commit, a `-dirty` flag, target triple) of the build that crashed, a random session id, and a record that the session did not end cleanly. A panic the app survived is kept too and offered at the next launch as a quiet notice. A short launch history (the last 5 launches: time and whether each ended cleanly) stays in the same folder; three unclean launches within five minutes start Waylode in safe mode, which skips mods and the saved session and never sends anything. Recent log lines are added to the report only if you tick **Include recent logs**.
- **Report lines:** the report ends with a `Crash-Signature` line (a hash of the crash kind, location and top in-crate frames, the same in every release) and a `Crash-Report-Id` line (a hash of this one report). They carry no personal data and exist so duplicates can be found and a retried post is not filed twice.
- **Before posting:** the confirmation step runs two read-only `gh` calls under your account: `gh api user` to show which account will post, and `gh search issues` on the project's repository for the signature, to offer an existing issue instead of a new one. Neither sends the report. A search that fails is shown as "couldn't check", never as "none found". Debug builds and builds with uncommitted changes cannot post; Open in browser still works.
- **Diagnostics bundle:** **Save a diagnostics bundle** writes a redacted zip into the `crash/` folder and opens that folder. It is never uploaded; you drag it into the issue yourself.
- **When anything leaves the device:** only when you press **Open in browser** (opens the project's prefilled new-issue page and copies the full report to your clipboard) or **Post with my GitHub account** (runs your own `gh` to create the issue on `bharathvbcr/GitPulse`, after showing the exact title and body). Both act as you, and the destination is fixed in the build.
- **Opting out:** turn the setting off, or choose **Don't send** or **Don't ask again for this crash** in the dialog.

---

## 2b. Opt-In Referral Installation Confirmation

- **Default & Status:** **Off**. Never runs automatically in the background or on startup, and requires no sign-in or cloud account. The wire contract is defined and enforced in CI ahead of client UI/transport wiring (no referral sender is wired into the application yet).
- **When explicitly triggered by the user:** Waylode sends a single confirmation payload to the fixed build-time HTTPS referral confirmation endpoint without opening a relay socket. As with any HTTPS request, the endpoint observes standard transport metadata (sender IP address and request timing).
- **Wire allowlist (strictly 4 fields):** `ref_code` (opaque referral token), `ephemeral_pub_key` (single-use cryptographic public key generated per claim, never derived from hardware IDs or OS keychain identity), `signature` (detached cryptographic signature over canonical claim bytes), and coarse `app_version` (`MAJOR.MINOR.PATCH` only, with no prerelease tag, commit SHA, dirty flag, username, or path).
- **Zero-PII payload safeguards:** `specs/003-primary-and-labs-editions/contracts/referral-signal.schema.json` sets `additionalProperties: false` and locks `default_enabled: false`, `requires_sign_in: false`, and `auto_background_send: false`, rejecting unknown keys and malformed values in the wire payload (emails, paths, hardware ID formats, credential tokens, non-coarse versions). Runtime properties that a JSON Schema cannot verify alone — such as fresh single-use key generation, non-hardware key provenance, opaque server-issued `ref_code` allocation, and canonical claim byte serialization — are enforced at the client/transport boundary.
- **Verified in CI:** `scripts/referral-privacy-contract.test.ts` verifies the wire allowlist schema, `edition-boundary.schema.json` privacy locks, and adversarial payload rejections.

---

## 3. Local-Only Operational Metrics (On-Device Only)

Certain features in the Waylode codebase use the word *"telemetry"* or *"metrics"* in internal type names. All of these are strictly **on-device** operational signals and are never uploaded or reported to Waylode:

| Feature / UI Surface | What It Reads | Where It Goes |
| --- | --- | --- |
| **Host Load Strip** | Local CPU, GPU, RAM, thermal pressure, and disk indicators | Desktop memory pressure governor & UI only |
| **Shell OSC Command Blocks** | Local terminal `OSC 7` / `OSC 133` exit codes and working directory | Desktop UI & paired E2EE remote observer session (only while remote control is explicitly enabled) |
| **Pulse Activity & Coverage** | Local `git log`, commit churn, and user-provided coverage reports | Desktop Insights view only |
| **Spend / Circuit-Breaker Counters** | Local agent session failure counts, tool-call rates, and local cost estimates | Local safety breakers & UI only (or user's own Space rollups if opted in on Labs branches) |
| **Open Diagnostics** | App version, platform, and recent redacted log lines | User clipboard only when explicitly copied |

---

## 4. Verification Commands

You can verify these contracts locally:

```bash
bun test scripts/update-privacy-contract.test.ts scripts/referral-privacy-contract.test.ts scripts/terminal-isolation-contract.test.ts
bun test scripts/dev-port.test.ts
```

For full details on data flows, encryption, and trust boundaries, see [PRIVACY.md](PRIVACY.md) and [docs/SECURITY.md](docs/SECURITY.md).
