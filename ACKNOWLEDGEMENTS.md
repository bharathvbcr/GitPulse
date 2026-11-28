# Acknowledgements

Waylode (formerly GitPulse) is built on the work of many open-source projects.
Thank you to their authors and maintainers.

This page credits the projects Waylode depends on most. The complete list of
every third-party package that ships in the app, with its license, is in
[THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md), generated from the
lockfiles by `node scripts/third-party-licenses.mjs`. Vendored and patched code
is described in [NOTICE](NOTICE).

## Application shell and interface

| Project | Used for | License |
| --- | --- | --- |
| [Tauri](https://github.com/tauri-apps/tauri) (`tauri`, `wry`, `tao`, `muda`) | Desktop shell, webview, windows and menus. Patched copies live under `src-tauri/framework/`. | Apache-2.0 OR MIT (`tao`: Apache-2.0) |
| [Svelte](https://github.com/sveltejs/svelte) | The interface | MIT |
| [xterm.js](https://github.com/xtermjs/xterm.js) and its addons | The terminal | MIT |
| [Lucide](https://github.com/lucide-icons/lucide) (`@lucide/svelte`) | Icons | ISC |
| [webkit2gtk-rs](https://github.com/tauri-apps/webkit2gtk-rs) and [libappindicator-rs](https://github.com/qDot/libappindicator-rs) | The Linux webview and tray icon | MIT |

## Git, storage and code intelligence

| Project | Used for | License |
| --- | --- | --- |
| gitoxide (`gix`) | Reading repositories, refs and objects | MIT OR Apache-2.0 |
| SQLite, through `rusqlite` and `libsqlite3-sys` | Task, ledger and index stores | SQLite is public domain; the bindings are MIT |
| tree-sitter | Parsing source for code intelligence | MIT |
| DevCouncil (`dc-*` and `devmap-*` crates, vendored under `src-tauri/vendored/`) | Code intelligence (DevMap), redaction, verification | MIT OR Apache-2.0 |
| [MarkDev](https://github.com/bharathvbcr/MarkDev) (`markdev-html`) | Markdown, math and diagram rendering | MIT OR Apache-2.0 |
| `pulldown-cmark` | Markdown parsing | MIT |

## Runtime and systems

| Project | Used for | License |
| --- | --- | --- |
| Tokio | Async runtime | MIT |
| Rayon | Parallel work | MIT OR Apache-2.0 |
| Serde | Serialization | MIT OR Apache-2.0 |
| `portable-pty` (from the WezTerm project) | Pseudo-terminals | MIT |
| `notify` | File watching (vendored under `src-tauri/framework/notify`) | CC0-1.0 |
| `snow` | Noise protocol for the encrypted remote-control tunnel (Labs) | Apache-2.0 OR MIT |

## Tools Waylode runs but does not ship

Waylode starts these when they are installed and you use the matching feature.
They are not bundled, and each has its own license:

- Git, and the GitHub CLI (`gh`)
- [Manvi](https://github.com/bharathvbcr/Manvi), for policy, workbench and agent hosting, and the DevCouncil CLI (`devmap`)
- Kingfisher, for the optional deep secrets scan
- Dependency audit tools: `cargo-audit`, `cargo-deny`, `cargo-crev`, `npm`,
  `bun`, `pip-audit`, `govulncheck`, `composer` and `bundler-audit`
- Coverage tools, the Firebase CLI, and the agent CLIs you launch (Claude Code,
  Codex and others)

## Built with

Development and build tooling that is not part of the shipped app: Rust and
Cargo, Bun, Vite, TypeScript, Tailwind CSS, and Vitest.

---

If your project is used here and is missing or misattributed, please open an
issue or a pull request.
