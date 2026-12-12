# Customization & Workspace Modes

Customizations are at the heart of Waylode. Whether you want a full multi-agent command center, a focused native Git client, or a distraction-free minimal workspace, Waylode adapts to your workflow—and more customization capabilities are on the way.

## Workspace Modes (Presets)

Switch modes anytime from **Settings → Profiles & Sync → Workspace Presets** or during first-run onboarding:

| Mode | What it enables | Best for |
| --- | --- | --- |
| **Full Agentic** | Every view, global surface (**Fleet**, **Tasks**, **Agents**), Mavi, DevMap, Manvi policy badges, full status bar, and background workers (**CI watch**, **Code map live refresh**). | Running multiple coding agents across repositories and worktrees. |
| **Pure Git** | Worktrees, commits, diffs, and Insights pulse with Mavi and the Agents surface disabled, harness badges off, and a full status bar. | Using Waylode purely as a fast, native Git client without agent planes or AI policy chrome. |
| **Minimal** | Distraction-free Code Explorer and History graph with a **Minimal** status bar, harness badges off, and Mavi, Insights, Fleet, Agents, CI watch, and Code map live refresh disabled. | Focused coding, diffing, and history review with minimal chrome and paused background polling. |

### Zen Mode & Status Bar Modes

- **Zen Mode**: strips away surrounding chrome so you can focus on the active pane.
- **Status Bar**: choose between **Full**, **Minimal** (compact branch and alerts), or **Hidden**. If host load is actively refusing launches, a hidden bar temporarily surfaces as Minimal so critical alerts are never missed.

## Themes, Brand Identity & Wallpapers

Configure visual appearance in **Settings → Appearance** (see [macOS appearance](MACOS_APPEARANCE.md) for glass material, contrast floors, and accessibility fallbacks):

- **32 built-in theme presets** grouped under category tabs in **Settings → Appearance**:
  - **Seasonal** (4): *Spring Blossom*, *Summer Coast*, *Autumn Ember*, *Winter Frost*
  - **Diurnal** (4, paired light/dark sets): *Morning Mist* ↔ *Alpine Dusk*, *Solstice Day* ↔ *Solstice Night*
  - **Festive** (3, with opt-in Festive highlights): *Winter Hearth*, *Lantern Festival*, *Vernal Equinox*
  - **Waylode Brand** (4): *Waylode Cobalt*, *Waylode Lodestar*, *VBCR Oxblood*, *Waylode Gilded*
  - **Developer** (8): *Pure Black*, *Amber CRT*, *Blueprint*, *Midnight IDE*, *Arctic*, *Solar Dark*, *Daylight*, *Paper*
  - **Sci-Fi** (9): *Neural HUD*, *Reactor*, *Crimson*, *Phosphor*, *Synthwave*, *Nebula*, *Orbital*, *Neon City*, *Hyperspace*
- **Diurnal Schedule**: local Dawn, Day, Dusk, and Night boundary scheduler with single-timer transitions (`startViewTransition`, respecting Reduce Motion) and per-appearance wallpaper bindings (`backdropByAppearance`).
- **My themes shelf**: save up to 24 custom or imported themes (`waylode-theme/1` and `gitpulse-theme/1` JSON files). Saved themes are re-validated on read and preserved across **Reset appearance**.
- **Brand logo styles & palettes** (on `main`): 3 logo styles (*Way-Arc*, *Folded Ribbon*, *Lode Compass*) and 4 palettes (*Cobalt*, *Lodestar*, *Oxblood*, *Gilded*), plus per-repository logos.
- **Wallpapers & material** (macOS): 11 built-in static SVG backdrops, 7 bundled offline CC0-1.0 WebP atmospheric backdrops with appearance polarity badges and inline SPDX license provenance, or your own raster image/video, adjustable glass/material intensity, opt-in **Liquid Glass** (macOS 26+), opt-in **120 Hz** rendering, and opt-in wallpaper motion.
- **Typography, density & accents**: UI and monospace font families, global UI font scale, density, accent colors, and corner radius scale.

## Views & Features

- **Views (`Settings → Views`)**: choose which views appear in the header navigation and reorder them. Hiding a view is cosmetic—it remains reachable via the Command Palette (`⌘K`) and the View menu.
- **Features (`Settings → Features`)**: turn off individual views, sections, global surfaces (`Fleet`, `Tasks`, `Agents`), UI chrome toggles (`Hide the terminal dock toggle`, `Hide the Manvi badge`, `Hide the host-load gauge`), and background workers (`CI watch`, `Code map live refresh`). Turning off a view, section, or surface closes every door to it (header tab, palette, menu, shortcut), while hiding a UI badge never disables underlying Manvi policy gates or host-load protections.

## Mods & Custom Keybindings

- **Declarative Mods (`Settings → Mods`, `waylode-mod/1`)**: extend Waylode with scoped, sanitized CSS, custom Command Palette commands, and status-bar slots. Every mod stays off until you explicitly enable its card (consent-gated by content hash), and **Help → Enable Safe Mode (Disable Mods)** disables all mods at once.
- **Custom Keybindings**: open the keyboard shortcuts window, click any chord to record a replacement, or click **Reset all** to restore defaults.
- **Command Palette (`⌘K`)**: 8 modes (`>`, `/`, `%`, `#`, `@`, `:`, `::`, `?`, with `~` suffix support on `::` queries).

## Portable Profiles

In **Settings → Profiles & Sync**, export or import:

- **UI Profiles (`waylode-profile/1`)**: portable JSON snapshots of your allow-listed appearance, layout, keybinding overrides, and `disabledFeatures` settings.
- **Tool Settings (`waylode-tools-export/1`)**: portable `tools.json` settings (secrets and protection modes are never exported or imported).

## More Coming Soon

Customization is an active, foundational part of Waylode. Upcoming additions include expanded mod extension points, additional workspace modes and layout presets, and richer per-workspace appearance and workflow tailoring.
