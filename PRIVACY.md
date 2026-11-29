# Waylode Privacy Policy & Data Handling

Waylode is a **local-first, zero-telemetry** desktop application. It has no centralized analytics service, tracking pixels, crash-upload backend, or remote account system.

## 1. Local Data & Zero Telemetry

- **Repository and workspace data** (commit graphs, diffs, worktree states, agent session transcripts, diagnostics logs, and preferences) are stored locally on your machine in your user configuration/data directories.
- **No analytics or phone-home telemetry**: Waylode does not transmit usage metrics, hardware fingerprints, repository names, file paths, or source code to the Waylode maintainers.
- **Strict Webview CSP**: The UI loads only bundled local assets (`default-src 'self'`). The only external image origin permitted by the CSP is HTTPS `<img>` content inside rendered Markdown READMEs (`referrerpolicy="no-referrer"`).

## 2. Optional Network Features

Network calls occur only when you invoke an action or explicitly enable a feature:

- **Git remotes & `gh` / `firebase` CLIs**: Remote fetch/push/PR/alert operations delegate to your local `git`, `gh`, and `firebase` tools using their existing OS credentials.
- **AI features**: Built-in local completions restrict transport to loopback (`127.0.0.1`, `localhost`, `[::1]`). Cloud models or Apple Intelligence are used only when explicitly selected.
- **Release checks (off by default)**: When enabled under **Settings → Updates**, Waylode runs `git ls-remote` at most once per day against its public GitHub repository to compare release tags. No tokens, paths, or telemetry are sent.

## 3. macOS Keep Awake Privacy Boundaries

Waylode's macOS Keep Awake feature (**Settings → Keep Awake**) operates locally on your Mac with the following strict privacy boundaries:

- **iPhone Hotspot Keychain Secret**: When you save a password for iPhone Hotspot failover, it is written directly to the macOS Keychain via `Security.framework` C APIs. Waylode never passes the password in process arguments, never stores it in plain JSON configuration files, and never echoes it back to the UI.
- **Opt-In Location Services (CoreWLAN SSID Verification)**: When iPhone Hotspot failover is enabled, macOS requires Location Services permission for CoreWLAN to read the active Wi-Fi SSID so Waylode can confirm failover state. Waylode reads **only** the connected Wi-Fi network's SSID during active Keep Awake failover checks; it never reads, stores, or transmits GPS or physical location coordinates.
- **Local System Telemetry & Journals**: Battery percentage, charging wattage, thermal state (`NSProcessInfo.thermalState`), clamshell lid state, running app bundle IDs, and CoreAudio output device names used for lid-closed power management remain strictly on-device in memory and in owner-only (`0700`/`0600`) local files under `<config>/awake/`.

## 4. Security & Vulnerability Reporting

For details on trust boundaries, credential isolation, and vulnerability reporting, see [docs/SECURITY.md](docs/SECURITY.md).
