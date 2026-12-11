# Onboarding walkthrough & Privacy & Permissions

[Documentation index](README.md) · [Getting started](GETTING_STARTED.md) · [Installation](INSTALLATION.md) · [Security](SECURITY.md)

Waylode separates **interactive product onboarding** from **OS permissions and repository trust**.
The 9-step walkthrough never grants OS access or trusts a repository behind your back, and the
**Privacy & Permissions** panel surfaces live bundle status, macOS System Settings breadcrumbs,
repository trust revocation, and capabilities Waylode does not request in one place.

---

## 9-step interactive walkthrough

On a fresh profile with no repository open, Waylode opens directly to the unobstructed Welcome screen
so you can open or clone a repository immediately. Start, resume, or replay the 9-step guided
walkthrough at any time from:

- **Welcome screen → Start guided walkthrough**
- **Help → Guided Walkthrough…** (native menu bar)
- **Settings → Appearance → Guided walkthrough → Replay tour**

All onboarding surfaces (`gp-welcome`, `ProductTour`, `SetupWizard`, the optional-tools first-run
card, and the Command Palette coach mark) are coordinated through a single frontend state machine
with deterministic priority (`setup-wizard` > `product-tour` > `welcome` > `first-run-card` >
`coach-mark`), so at most one surface renders on `LAYERS.TOUR` at any moment. When opened from
Settings, the Settings dialog closes automatically so the walkthrough's live spotlights can point at
header and workspace controls underneath.

### Walkthrough chapters & clickable pills

Every step shows **clickable chapter pills** in the header/progress strip so you can jump directly
to any chapter, move forward/backward with **Continue** / **Skip step** / **Back**, or defer
anytime with **Later**, the close button, or `Escape`.

| # | Chapter | Focus & interactive actions |
| --- | --- | --- |
| 1 | **Welcome** | Introduces the local-first workspace model ("Your work, in one place") and how optional steps work. |
| 2 | **Repository & Trust** | Guides opening or cloning a repository with **Choose a repository** and reviewing **Trust and Open**. Canceling the picker keeps you on the step without claiming success. |
| 3 | **Five Views & 11 Lenses** | Interactive switcher for **Work** (`F10`), **Mavi** (`⌥⌘4` / `Ctrl+Shift+4`), **Code** (`⌥⌘1` / `Ctrl+Shift+1`), **History** (`⌥⌘2` / `Ctrl+Shift+2`), and **Insights** (`⌥⌘3` / `Ctrl+Shift+3`), explaining their 11 lenses. |
| 4 | **Workspace — Fleet, Agents & Terminal Dock** | Covers the three global/docked surfaces: **Fleet** (`⌘⇧F` / `Ctrl+Shift+F`), **Agents** plane (`⌘⇧A` / `Ctrl+Shift+A`), and persistent **Terminal Dock** (`⌃\`` / `Ctrl+\``). |
| 5 | **Shared Task Board** | Opens the real 5-column **Tasks** board (Backlog, Ready, In progress, Review, Done) without creating placeholder cards, and explains `waylode_add_task` and card-to-agent handoffs. |
| 6 | **Connect Agents & Optional Tools** | Explains bundled MCP tools and optional CLIs (DevCouncil, Manvi, `gh`) and hands off installation directly to **Setup Wizard** (**Open Setup Wizard**) alongside **Open Agent Settings**. |
| 7 | **Privacy & Permissions** | Opens **Settings → Privacy & Permissions** (without modifying grants or credentials), explaining OS folder access, Repository Trust, and capabilities Waylode does not request. |
| 8 | **Command Palette & Power Tips** | Highlights `⌘K` / `Ctrl+K` with all 8 modes (`>` commands, `/` files, `%` repos, `#` commits, `@` branches, `:` symbols, `::` workspace symbols, `?` help) and `⌥1`–`⌥4` section chords. Reaching this chapter (or finishing the walkthrough) marks the `coach-palette` tip as seen so the duplicate Command Palette hint does not reappear. |
| 9 | **Ready Checklist** | Summarizes completed vs. skipped chapters and offers **Finish** (or **Finish and open a repository**) to record completion. |

### Persistence, unified reset & error recovery

- **Storage keys:** Walkthrough progress is saved locally in `gitpulse.product-tour.v1` inside the
  webview's `localStorage`, coach marks are stored in `gitpulse_interface_prefs`, and optional-tool
  setup dismissal/completion is stored in `tools.json` — all local-first and independent of OS trust
  grants.
- **Unified reset:** **Settings → Appearance → Onboarding & first-run tips → Reset onboarding**
  resets walkthrough progress, first-run coach marks, and `tools.json` optional-tool dismissal
  together in one action.
- **Resume & replay:** Deferring (`Later` / `Escape`) preserves your current chapter so reopening
  resumes where you left off. Clicking **Finish** records completion; replaying afterward starts
  from Chapter 1 (Welcome). Reloading or crashing mid-tour resumes the active chapter.
- **Explicit storage failure handling:** Corrupt state resets safely to Chapter 1. If `localStorage`
  cannot be read or written, the guide surfaces an alert instead of silently claiming completion and
  offers **Close without saving** for a session-only exit.
- **Live guide accessibility:** Chapters 2–8 run as live non-modal guides beside the spotlighted
  control. Use **Focus highlighted control** to move keyboard focus directly to the spotlighted UI
  target; small viewports scroll the card body cleanly.

---

## Privacy & Permissions panel

Open the Privacy & Permissions panel anytime from:

- **Help → Privacy & Permissions…** (native menu bar)
- **Settings → Privacy & Permissions**

The panel enforces an **asks for no macOS permissions at launch** rule: Waylode never triggers macOS TCC
dialogs on startup or in the background. Permissions are only requested by macOS when you
explicitly trigger an action that requires them, or when you follow a System Settings deep link.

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
| **Files & Folders** *(Desktop, Documents, Downloads)* | Needed only when you open or clone repositories stored inside `~/Desktop`, `~/Documents`, or `~/Downloads`. (`NSDesktopFolderUsageDescription`, `NSDocumentsFolderUsageDescription`, `NSDownloadsFolderUsageDescription`) | **System Settings → Privacy & Security → Files and Folders → Waylode** | **Asks for no macOS permissions at launch.** macOS prompts once when you pick a repository inside a protected folder. Deep-link opens the Files & Folders pane if previously denied. |
| **Notifications** | Optional desktop alerts for agent attention requests (`needs_input`), blocked worktrees, and completed background tasks. | **System Settings → Notifications → Waylode** | **Opt-in.** Never alerts without user action or enabled notification settings. Deep-link opens Notifications settings. |
| **Full Disk Access** *(optional)* | **Not required** for normal repositories. Only needed if you explicitly inspect protected system paths or Time Machine snapshots. | **System Settings → Privacy & Security → Full Disk Access** | **Never prompted automatically.** Guidance and System Settings deep-link are available in the panel if you ever choose to grant it; toggling it requires relaunching Waylode. |
| **Automation** *(Apple events)* | Only needed when external scripts or agents drive or quit Waylode via Apple events (`osascript`). | **System Settings → Privacy & Security → Automation** | **On-demand by OS.** macOS prompts the calling terminal/agent only when an Apple event is actually sent. |
| **Login Items & Background Activity** | Controls optional **Launch at login** (`--background` menu-bar mode) and the optional background hygiene LaunchAgent. | **System Settings → General → Login Items & Extensions** | **Off by default.** Managed explicitly via Settings toggles; deep-link opens Login Items. |

### 3. Trusted Repositories Management & Revocation

Repository trust is Waylode's own execution boundary, independent of macOS folder permissions:

- **What trust covers:** Allows a repository's Git hooks, `core.fsmonitor`/helpers, `.gitpulse/hooks`
  lifecycle hooks, project tools, and trust-gated MCP writes (`waylode_add_task`,
  `waylode_worktree_*`, etc.) to run with your user account permissions.
- **How grants are bound:** Bound to the repository's canonical common `.git` directory (path, inode,
  and birth time), so linked worktrees share the parent repository's grant while symlink/gitfile
  spoofs are rejected.
- **Revocation:** The **Privacy & Permissions** panel (as well as the repository tab context menu)
  lists trusted repositories and lets you revoke trust in one click. Revoking trust immediately
  stops hooks, watchers, indexing, and MCP writes for that repository and all its linked worktrees.
- **Allowed automatically (inert repositories):** a repository whose own Git setup names no program to run
  (no hooks but samples, no `include`, no submodule) opens with no prompt, and Git and the repository read
  tools work in it. Staging, committing, stashing, scripts, installs, agents, terminals and the task board
  still ask; the sidebar says so and offers **Trust**. This is Unix only.
- **Trusted folders:** **Settings → Agents → Trusted folders** (or the `Trust <parent folder>` choice in the
  trust prompt) trusts every repository inside a folder, including ones added later. The home folder and what
  contains it, temporary and shared folders, Downloads, the Trash and drive-holding folders cannot be trusted,
  a folder another account owns or can write is refused, and at most 32 folders can be trusted
  ([Security](SECURITY.md) has the full rules).
- **Revoking means "always ask":** revoking a repository also records that it is to be asked about, which
  overrides both an inert Git setup and a trusted folder, so Git and the read tools stop working in it too,
  until you trust it again.
- **Person-only authority:** `waylode-mcp` and agent hooks never grant repository trust. On macOS the desktop
  app does. On a host with no desktop (a headless Linux build from source; no Linux build is published) the
  person runs `waylode-mcp trust <path>` in a terminal, and an agent must not.

### 4. Capabilities Waylode Does Not Request

Waylode is local-first with no analytics dependency added (full network audit pending) and omits invasive OS entitlements.
The following capabilities are **never requested**:

| Capability | Status | Details |
| --- | --- | --- |
| **Camera** | Never requested | No `NSCameraUsageDescription`; Waylode never accesses video hardware. |
| **Microphone** | Never requested | No `NSMicrophoneUsageDescription`; no voice or audio capture. |
| **Screen Recording** | Never requested | Never captures pixels or other windows on your screen. |
| **Accessibility / Input Monitoring** | Never requested | No global keystroke logging, mouse interception, or UI scripting. |
| **Contacts / Calendar / Photos** | Never requested | Never accesses personal Apple databases or photo libraries. |
| **Remote Telemetry** | None added | Local-first; no analytics dependency added (full network audit pending). Waylode Primary makes no relay or account connections; optional **Waylode Labs** features (in development and testing) connect only when you explicitly sign in and opt in. Network traffic occurs only for Git remotes, `gh` CLI actions you trigger, opt-in release checks (`git ls-remote`), optional tool installs, or configured AI/agent providers. |

---

## Verification

- `bun run test -- src/lib/tools/productTour.test.ts src/lib/tools/productTourTarget.test.ts scripts/onboarding-contract.test.ts`
  checks walkthrough persistence, chapter navigation, corrupt/unavailable storage recovery,
  viewport placement, native purpose strings, and App integration.
- `bun run test:browser -- --harness onboarding` and `bun run test:webkit -- --harness onboarding`
  verify the live walkthrough and focus management in Chrome and native macOS WebKit.
- `/harness/onboarding.html` provides a standalone manual preview (`?check=1` runs assertions).
