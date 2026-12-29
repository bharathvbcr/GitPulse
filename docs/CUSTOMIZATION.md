# Customization & Workspace Modes

Customizations are at the heart of Waylode. Whether you want a full multi-agent command center, a focused native Git client, or a distraction-free minimal workspace, Waylode adapts to your workflow—and more customization capabilities are on the way.

## Workspace Modes (Presets)

Switch modes anytime from **Settings → Profiles & Sync → Workspace Presets** or during first-run onboarding:

| Mode | What it enables | Best for |
| --- | --- | --- |
| **Full Agentic** | Every view, global surface (**Fleet**, **Tasks**, **Agents**), Manvi chat, DevMap, Manvi policy badges, full status bar, and background workers (**CI watch**, **Code map live refresh**). | Running multiple coding agents across repositories and worktrees. |
| **Pure Git** | Worktrees, commits, diffs, and Insights pulse with Manvi and the Agents surface disabled, harness badges off, and a full status bar. | Using Waylode purely as a fast, native Git client without agent planes or AI policy chrome. |
| **Minimal** | Distraction-free Code Explorer and History graph with a **Minimal** status bar, harness badges off, and Manvi, Insights, Fleet, Agents, CI watch, and Code map live refresh disabled. | Focused coding, diffing, and history review with minimal chrome and paused background polling. |

### Zen Mode & Status Bar Modes

- **Zen Mode**: strips away surrounding chrome so you can focus on the active pane.
- **Status Bar**: choose between **Full**, **Minimal** (compact branch and alerts), or **Hidden**. If host load is actively refusing launches, a hidden bar temporarily surfaces as Minimal so critical alerts are never missed.

## Themes, Brand Identity & Wallpapers

Configure visual appearance in **Settings → Appearance** (see [macOS appearance](MACOS_APPEARANCE.md) for glass material, contrast floors, and accessibility fallbacks):

- **21 built-in theme presets** on `main` (17 in `v0.2.0-beta.1`), grouped into:
  - **Waylode Brand** (4, on `main`): *Waylode Cobalt*, *Waylode Lodestar*, *VBCR Oxblood*, *Waylode Gilded*
  - **Standard** (7): *Neural HUD*, *Reactor*, *Pure Black*, *Crimson*, *Phosphor*, *Synthwave*, *Paper*
  - **Developer** (6): *Amber CRT*, *Blueprint*, *Midnight IDE*, *Arctic*, *Solar Dark*, *Daylight*
  - **Science Fiction** (4): *Nebula*, *Orbital*, *Neon City*, *Hyperspace*
- **My themes shelf**: save up to 24 custom or imported themes (`waylode-theme/1` and `gitpulse-theme/1` JSON files). Saved themes are re-validated on read and preserved across **Reset appearance**.
- **Brand logo styles & palettes** (on `main`): 3 logo styles (*Way-Arc*, *Folded Ribbon*, *Lode Compass*) and 4 palettes (*Cobalt*, *Lodestar*, *Oxblood*, *Gilded*), plus per-repository logos.
- **Wallpapers & material** (macOS): 11 built-in static SVG backdrops or your own raster image, adjustable glass/material intensity, opt-in **Liquid Glass** (macOS 26+), opt-in **120 Hz** rendering, and opt-in wallpaper motion.
- **Typography, density & accents**: UI and monospace font families, global UI font scale, density, accent colors, and corner radius scale.

## Views & Features

- **Views (`Settings → Views`)**: choose which views appear in the header navigation and reorder them. Hiding a view is cosmetic—it remains reachable via the Command Palette (`⌘K`) and the View menu.
- **Features (`Settings → Features`)**: turn off individual views, sections, global surfaces (`Fleet`, `Tasks`, `Agents`), UI chrome toggles (`Hide the terminal dock toggle`, `Hide the Manvi badge`, `Hide the host-load gauge`), and background workers (`CI watch`, `Code map live refresh`). Turning off a view, section, or surface closes every door to it (header tab, palette, menu, shortcut), while hiding a UI badge never disables underlying Manvi policy gates or host-load protections.

## Mods & Custom Keybindings

- **Declarative Mods (`Settings → Mods`, `waylode-mod/1`)**: extend Waylode with scoped, sanitized CSS, custom Command Palette commands, and status-bar, title-bar and sidebar slots. Every mod stays off until you explicitly enable its card (consent-gated by content hash), and **Help → Enable Safe Mode (Disable Mods)** disables all mods at once.
- **Custom Keybindings**: open the keyboard shortcuts window, click any chord to record a replacement, or click **Reset all** to restore defaults.
- **Command Palette (`⌘K`)**: 10 modes (no prefix searches everything; `>`, `/`, `"`, `%`, `#`, `@`, `:`, `::`, `?` search one kind, with `~` suffix support on `::` queries).

## Portable Profiles

In **Settings → Profiles & Sync**, export or import:

- **UI Profiles (`waylode-profile/1`)**: portable JSON snapshots of your allow-listed appearance, layout, keybinding overrides, and `disabledFeatures` settings.
- **Tool Settings (`waylode-tools-export/1`)**: portable `tools.json` settings (secrets and protection modes are never exported or imported).

## Sync Settings Through a Folder

**Settings → Profiles & Sync → Sync settings through a folder** keeps several computers in step without an account or a server. Choose the same folder on each: one that iCloud Drive, Dropbox or Syncthing already keeps, or a dotfiles repository. Waylode only reads and writes `waylode-settings.json` there, and your sync app or `git` moves it.

- **What syncs:** the settings in a UI profile (accent, fonts, density and other appearance settings, layout, features that are off, and shortcuts), except Zen mode. The light, dark or system theme is set on each computer. Waylode never puts secrets, trusted repositories, approvals, protection modes, terminal recipes or repository paths in the file, and a file that names one has no effect. What someone else added to the file is kept there, so look through a file you did not start before you publish it.
- **When:** at start, when you come back to the window, and shortly after you change a setting.
- **Conflicts:** when a setting was changed on two computers, both values are shown and neither is changed until you choose. This includes a change that your sync app dropped in favour of another computer's copy. The other settings keep syncing.
- **When something is wrong:** a file that is damaged, from a newer version, or in a folder that is not there is left alone, and the card says why. If the file has gone from the folder, Waylode asks before it writes it again.
- **Stop syncing** leaves the file in the folder and your settings as they are.
- **Shortcuts always ask.** A shortcut can approve what an agent asks for, or push, so a change to shortcuts from the folder is shown in full and used only when you say so. They count as one setting.
- **Features turned back on ask too.** A change from the folder that turns on a feature you turned off here is shown first. One that only turns features off is used.
- **If this computer loses its preferences,** for example because the app's storage was cleared, the defaults it starts with are shown beside the folder's values and are not sent to the other computers. Settings that cannot be saved here are not sent either.
- **Features your organization turned off** are not written to the file, and a file cannot turn them on.

## More Coming Soon

Customization is an active, foundational part of Waylode. Upcoming additions include expanded mod extension points, additional workspace modes and layout presets, and richer per-workspace appearance and workflow tailoring.
