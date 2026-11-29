# Data Model: 005 - Feature Enablement, Finer Visibility & Mods

## FeatureSettings (`tools.json` → `features`)

The schema is `contracts/feature-settings.schema.json`.

| Field | Type | Notes |
| --- | --- | --- |
| `disabled` | array of feature id strings | At most 64 entries, each at most 64 bytes, matching `^(view:[a-z]+|section:[a-z]+:[a-z]+|(bg|surface|hide):-*[a-z][a-z-]*)$`. Ids this build does not know are kept on write and ignored on read. |

Rust-side state, never serialized:

| Field | Type | Notes |
| --- | --- | --- |
| `unreadable` | bool | The block was present and could not be parsed or broke a bound. Everything is enabled, and a save is refused. |
| `raw` | JSON value | The unreadable block, written back as it was read. |

## Feature ids

| Kind | Ids | Enforced by |
| --- | --- | --- |
| View | `view:mavi`, `view:code`, `view:history`, `view:insights` | Frontend (clamp and doors). Rust checks shape, and leaves pinned ids (`PINNED_FEATURES`) out of what it reports as off. |
| Section | `section:<view>:<section>` for every non-landing section in `VIEW_REGISTRY`: `work:remote`, `work:tasks`, `code:map`, `history:diff`, `insights:coverage`, `insights:health`, `insights:storage` | Frontend. The ids are the native menu's own ids. |
| Surface | `surface:fleet`, `surface:tasks`, `surface:agents` | Frontend. Off closes every door to the plane: header tab, palette, native menu, shortcut. Mirrored by `KNOWN_SURFACE_FEATURES` under a parity test. |
| Hide | `hide:terminal`, `hide:manvi`, `hide:host-load` | Frontend. These only hide something that is drawn (the dock toggle, the Manvi badge, the host-load gauge) and are labelled "Hide …" in Settings. They never turn a protection off: hiding the Manvi badge leaves the policy gate judging every agent command, and hiding the gauge leaves host-load sampling running. Mirrored by `KNOWN_HIDE_FEATURES` under a parity test. |
| Background | `bg:ci-watch`, `bg:devmap-live-refresh` (`bg:verification-sweep` deferred: cards awaiting verification cannot yet say the sweep is off) | Rust (`KNOWN_BACKGROUND_FEATURES`). The TS catalog mirrors it under a parity test. |

## Pinned (never disableable)

| Id | Reason |
| --- | --- |
| `view:work` | The conflict editor lives in Work; `pinnedVisibleReason` exists to keep that door open. |
| `section:work:overview`, `section:code:explorer`, `section:history:graph`, `section:insights:pulse` | Each view's landing section, so an enabled view always has a pane. |
| Settings, command palette, minimal status-bar alert strip | Recovery: a user can never disable their way out. |

## Effective availability

`available(id) = edition gate allows (spec 003) ∧ id ∉ disabled ∧ host requirement met`

- **Never widens:** enablement only narrows what the edition gate allows.
- **Cosmetic layer:** `hiddenViews` stays on top, and a hidden view that is enabled keeps every door except the header.

## Clamp (pure)

`clampView(tab, section, disabled) → {tab, section}`:

1. A disabled view becomes `work` / `overview`.
2. A disabled section becomes its view's landing section.
3. The input is never mutated, and the persisted session keeps the original value.

## Waylode MCP

`waylode_status.features = { disabled: string[], unreadable: bool }`. It is read-only.
