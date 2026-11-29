# Onboarding walkthrough & OS permissions

[Documentation index](README.md) · [Getting started](GETTING_STARTED.md) · [Installation](INSTALLATION.md) · [Security](SECURITY.md)

Waylode separates **interactive product onboarding** from **OS permissions and repository trust**.
The 6-step walkthrough never grants OS access or trusts a repository behind your back, and
macOS permissions remain on-demand rather than prompted at launch.

---

## 6-step interactive walkthrough

The guided walkthrough opens automatically the first time Waylode runs in a webview profile
(and introduces itself to existing profiles without saved tour progress). You can replay or
resume it at any time from:

- **Settings → Appearance → Guided walkthrough → Replay Tour**

When opened from Settings, the Settings dialog closes automatically so the walkthrough's live
spotlights can point at header and workspace controls underneath.

### Walkthrough steps

Move forward/backward with **Start tour** / **Continue** / **Skip step** / **Back**, or defer
anytime with **Later**, the close button, or `Escape`.

| # | Step (`TOUR_STEPS`) | Heading & focus |
| --- | --- | --- |
| 1 | `welcome` | **Your work, in one place** — Introduces the workspace tour and Settings replay path. |
| 2 | `repository` | **Start with a repository** — Guides opening a repository with **Choose a repository** and reviewing repository trust when asked. Canceling the picker keeps you on the step without claiming success. |
| 3 | `views` | **Find your way around** — Interactive view switcher for **Work**, **Mavi**, **Code**, **History**, and **Insights**, plus `⌘K` / `Ctrl+K` hint. |
| 4 | `tasks` | **Turn an idea into a task** — Opens **Tasks** without creating placeholder cards, and offers **Set up optional tools** for DevMap and Manvi. |
| 5 | `permissions` | **Access, on your terms** — Explains OS folder access vs. repository trust and offers **Open Settings** (no permission grant is required to continue). |
| 6 | `ready` | **Ready when you are** — Offers **Finish** or **Finish and open a repository** to record completion. |

### Persistence & error recovery

- **Storage key:** Progress is saved locally in `gitpulse.product-tour.v1` inside the webview's
  `localStorage`, completely independent of CLI installation, repository state, or OS trust grants.
- **Resume & replay:** Deferring (`Later` / `Escape`) preserves your current step so reopening
  resumes where you left off. Clicking **Finish** records completion; replaying afterward starts
  from step 1 (`welcome`). Reloading or crashing mid-tour resumes the active step.
- **Explicit storage failure handling:** Corrupt state resets safely to step 1 (`welcome`). If `localStorage`
  cannot be read or written, the guide surfaces an alert instead of silently claiming completion and
  offers **Close without saving** for a session-only exit.
- **Live guide accessibility:** Steps 2–5 run as live non-modal guides beside the spotlighted
  control. Use **Focus highlighted control** to move keyboard focus directly to the spotlighted UI
  target; small viewports scroll the card body cleanly.

---

## OS permissions & Repository Trust

Waylode enforces an **asks for no macOS permissions at launch** rule: it never triggers macOS TCC
dialogs on startup or in the background. Permissions are only requested by macOS when you
explicitly trigger an action that requires them.

### 1. App Bundle & Signing Status

Waylode inspects its running bundle location and code-signing identity and displays clear status
diagnostics:

- **App Translocation warning:** If macOS launched `Waylode.app` directly from a mounted `.dmg`
  or `~/Downloads` under `/private/var/folders/.../AppTranslocation/...`, macOS randomizes the path
  on every launch. Translocated apps lose TCC permission persistence across launches and are
  blocked from creating persistent `~/.local/bin` CLI symlinks via **Connect your agent**. Move
  `Waylode.app` into `/Applications` and relaunch.
- **Developer ID vs. ad-hoc signing TCC behavior:**
  - **Team / Developer ID signed builds** preserve a stable team + bundle identifier across updates
    and rebuilds, so macOS TCC permissions and LaunchAgent pins stay valid.
  - **Ad-hoc signed beta builds** (`signingIdentity: "-"`, no Developer ID certificate) are sealed
    per build hash. macOS treats a replaced ad-hoc build as a new binary for TCC grants (such as
    Automation, Full Disk Access, or LaunchAgent pins), and Gatekeeper requires clearing quarantine
    on `/Applications/Waylode.app` (`xattr -dr com.apple.quarantine /Applications/Waylode.app`) if
    you choose to trust the downloaded beta.

### 2. macOS Permissions Table

| Permission | Live status & why Waylode uses it | System Settings breadcrumb | Deep-link & prompt behavior |
| --- | --- | --- | --- |
| **Files & Folders** *(Desktop, Documents, Downloads)* | Needed only when you open or clone repositories stored inside `~/Desktop`, `~/Documents`, or `~/Downloads`. (`NSDesktopFolderUsageDescription`, `NSDocumentsFolderUsageDescription`, `NSDownloadsFolderUsageDescription`) | **System Settings → Privacy & Security → Files and Folders → Waylode** | **Asks for no macOS permissions at launch.** macOS prompts once when you pick a repository inside a protected folder. |
| **Notifications** | Optional desktop alerts for agent attention requests (`needs_input`), blocked worktrees, and completed background tasks. | **System Settings → Notifications → Waylode** | **Opt-in.** Never alerts without user action or enabled notification settings. |
| **Full Disk Access** *(optional)* | **Not required** for normal repositories. Only needed if you explicitly inspect protected system paths or Time Machine snapshots. | **System Settings → Privacy & Security → Full Disk Access** | **Never prompted automatically.** |
| **Automation** *(Apple events)* | Only needed when external scripts or agents drive or quit Waylode via Apple events (`osascript`). | **System Settings → Privacy & Security → Automation** | **On-demand by OS.** macOS prompts the calling terminal/agent only when an Apple event is actually sent. |
| **Login Items & Background Activity** | Controls optional **Launch at login** (`--background` menu-bar mode) and the optional background hygiene LaunchAgent. | **System Settings → General → Login Items & Extensions** | **Off by default.** Managed explicitly via Settings toggles. |

### 3. Trusted Repositories Management & Revocation

Repository trust is Waylode's own execution boundary, independent of macOS folder permissions:

- **What trust covers:** Allows a repository's Git hooks, `core.fsmonitor`/helpers, `.gitpulse/hooks`
  lifecycle hooks, project tools, and trust-gated MCP writes (`waylode_add_task`,
  `waylode_worktree_*`, etc.) to run with your user account permissions.
- **How grants are bound:** Bound to the repository's canonical common `.git` directory (path, inode,
  and birth time), so linked worktrees share the parent repository's grant while symlink/gitfile
  spoofs are rejected.
- **Revocation:** Use the repository tab's **Revoke repository trust** context menu action to close
  the tab and block subsequent hooks, watchers, indexing, and MCP writes for that repository and all
  its linked worktrees.
- **Desktop-only authority:** `waylode-mcp` and agent hooks can never grant repository trust.

### 4. Capabilities Waylode Does Not Request

Waylode is local-first with no telemetry or analytics SDK and omits invasive OS entitlements. The network paths traced so far are listed in [PRIVACY.md](../PRIVACY.md).
The following capabilities are **never requested**:

| Capability | Status | Details |
| --- | --- | --- |
| **Camera** | Never requested | No `NSCameraUsageDescription`; Waylode never accesses video hardware. |
| **Microphone** | Never requested | No `NSMicrophoneUsageDescription`; no voice or audio capture. |
| **Screen Recording** | Never requested | Never captures pixels or other windows on your screen. |
| **Accessibility / Input Monitoring** | Never requested | No global keystroke logging, mouse interception, or UI scripting. |
| **Contacts / Calendar / Photos** | Never requested | Never accesses personal Apple databases or photo libraries. |
| **Remote Telemetry** | None found | No telemetry, analytics or crash-reporting SDK. Network traffic goes to Git remotes, GitHub through your `gh` CLI (some of it by default: the alert scan, author pictures, the Work and GitHub panels), dependency audits in Health, opt-in release checks (`git ls-remote`), optional tool installs, and configured AI/agent providers. See [PRIVACY.md](../PRIVACY.md). |

---

## Verification

- `bun run test -- src/lib/tools/productTour.test.ts src/lib/tools/productTourTarget.test.ts scripts/onboarding-contract.test.ts`
  checks walkthrough persistence, chapter navigation, corrupt/unavailable storage recovery,
  viewport placement, native purpose strings, and App integration.
- `bun run test:browser -- --harness onboarding` and `bun run test:webkit -- --harness onboarding`
  verify the live walkthrough and focus management in Chrome and native macOS WebKit.
- `/harness/onboarding.html` provides a standalone manual preview (`?check=1` runs assertions).
