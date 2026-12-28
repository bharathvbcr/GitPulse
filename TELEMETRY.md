# Waylode Telemetry Notice

**Waylode is local-first with no analytics dependency added: it builds in no product telemetry, usage analytics, behavioral tracking or automatic crash reporting. A full network audit is pending.**

This notice explains both what Waylode **never transmits** off your machine and what **local-only operational metrics** exist inside the UI so engineers and auditors inspecting the codebase have complete clarity.

---

## 1. No Analytics Dependency (Network Audit Pending)

- **No analytics or phone-home SDKs:** no PostHog, Sentry, Google Analytics, Mixpanel, OpenTelemetry collector, or ad/tracking SDK is declared in `src-tauri/Cargo.toml`, `package.json` or `apps/mobile/package.json`, which cover Waylode Desktop, its CLI helpers (`waylode-mcp`, `waylode-hook`, `waylode-ptyd`, `waylode-worktree`) and Mobile. The full network audit that would confirm no other path sends data is still pending.
- **No hidden CDN requests:** The desktop webview Content Security Policy (`default-src 'self'`; `script-src 'self'`) prohibits remote scripts and third-party trackers.
- **No Waylode collection server:** Waylode operates no server that receives hardware IDs, MAC addresses, repository names, file paths, or code metrics. Git remotes, GitHub and the providers you configure receive what those tools send, under their own policies.
- **On by default, and not telemetry:** eight things can use the network without being asked. None of them sends anything to Waylode. The first has no setting that turns it off; the others can be turned off where shown. What each sends is in [PRIVACY.md](PRIVACY.md).
  - When a repository opens on the Work view, Waylode asks GitHub for its pull requests, issues, workflow runs and releases, through your own `gh`.
  - When Health is open, the audit tools on your machine (such as `npm audit`) check the project's dependencies with their registries and vulnerability databases (Settings → Features → Insights → Health turns off all of Health).
  - When a repository opens, Waylode asks GitHub for its security alerts (Settings → Analysis → Check GitHub alerts on launch).
  - The commit graph loads authors' profile pictures from GitHub (Settings → Commit graph → GitHub profile pictures).
  - While a task's agent works on its own branch, Waylode asks GitHub how CI went there (Settings → Features → CI watch).
  - When an agent reports a task done, Manvi's model is sent the task's title and acceptance criteria, the changed paths, part of the diff, the results of local checks and the names of related tests, and can read other files in that worktree, to check the work. Claude, Manvi's default, is used only after you allow it (Settings → Agents → Verify finished tasks automatically) or choose Claude for Manvi yourself.
  - When a task's title or description is saved and a model has been chosen, the task is sent to that model for a clearer wording (Tasks → Auto → Stop automatic suggestions).
  - If you allow the steward to use Claude, or choose Claude for Manvi yourself, Claude is sent memory, processor and disk figures while the machine is under load and an agent is active (Settings → Agents → Manvi system steward).
- **Off until you turn it on or ask for it, and not telemetry:** these send nothing to Waylode either. What each sends, and where, is in [PRIVACY.md](PRIVACY.md).
  - **AI review** sends a diff to the model your AI features use, which is Claude if Manvi is set to it. It runs when you press **Review with AI**, or for finished agent runs in a repository where you turned that on.
  - **Pull request review by Manvi** sends a pull request's title, description and changes to the model Manvi is set to (Settings → Agents → Review pull requests with Manvi). It asks before each one.
  - **Provenance notes sharing** sends Waylode's notes about commits that are already there to the repository's own Git remote, once you turn it on for that repository (`wl provenance config --notes-sync true`, or with Manvi installed `git config --local waylode.provenanceNotesSync true` in your own terminal).
  - **Continuing after a usage limit** sends "Continue from where you left off." to the thread's own agent, which goes on with its provider (Settings → Agents → Continue Manvi threads after a usage limit resets).
  - **CI results for Manvi threads** asks GitHub how CI went on a Manvi thread's branch, through your own `gh` (Settings → Agents → Tell me when CI finishes on a Manvi thread's branch). It needs CI watch to be on.

---

## 2. Opt-In Release Check

- **Default:** **Off**.
- **When explicitly enabled in Settings → Updates:** Waylode fetches the signed manifest of its update channel over HTTPS, at most once per day, from the `update-channels` release of `bharathvbcr/GitPulse` on GitHub (or the update address an enterprise policy sets) to check whether a newer version exists.
- **Data sent:** None beyond a standard unauthenticated HTTPS download, whose address names the channel (stable or beta). No user tokens, repository paths, install ID or hardware telemetry are sent.
- **Update downloads:** made only when an update is applied, over HTTPS, without a token.
- **Labs channels are the one exception:** with a Labs update channel and both `WAYLODE_UPDATER_BROKER_URL` and `WAYLODE_ACCOUNT_SESSION_TOKEN` set in the environment, the updater sends that account session token to that broker, to check the entitlement and fetch the Labs manifest. It goes to no other host, and nothing is sent when an enterprise policy disables updates. The exact cases are in [docs/SECURITY.md](docs/SECURITY.md) (*Opt-In Release Checks*).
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
bun test scripts/update-privacy-contract.test.ts scripts/terminal-isolation-contract.test.ts
bun test scripts/dev-port.test.ts
```

For full details on data flows, encryption, and trust boundaries, see [PRIVACY.md](PRIVACY.md) and [docs/SECURITY.md](docs/SECURITY.md).
