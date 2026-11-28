# Waylode Telemetry Notice

**Waylode has no telemetry, analytics or crash-reporting SDK, and no Waylode
server to report to.** We found no code that reports how you use the app, which
repositories you open, or what your machine is like to the project. The source
audit behind this is still in progress; its open areas are listed in
[PRIVACY.md](PRIVACY.md#5-audit-gaps).

This is not the same as "no network". Waylode uses the network for Git, GitHub,
dependency audits, opt-in release checks and the tools you connect. Every network
path we have traced is listed in [PRIVACY.md](PRIVACY.md), with its default and
how to turn it off.

---

## 1. How this was checked

- **No analytics or crash SDKs.** None of Sentry, PostHog, Mixpanel, Segment,
  Amplitude, Datadog, Bugsnag, Google Analytics or an OpenTelemetry exporter
  appears in these manifests and lockfiles:
  - `package.json`
  - `bun.lock`
  - `src-tauri/Cargo.toml` and `src-tauri/Cargo.lock`
  - `crates/waylode-worktree/Cargo.toml`
  - `src-tauri/crates/waylode-protocol/Cargo.toml`
  - the vendored crates
  - `apps/mobile/package.json`

  This was a source audit of `main` on 2026-11-28.
- **The webview cannot phone home.** Its Content Security Policy
  (`src-tauri/tauri.conf.json`) limits `connect-src` to `'self' ipc:
  http://ipc.localhost` and `script-src` to `'self'`. It loads no remote scripts or
  styles. The only remote loads it allows are `https:` images: GitHub avatars, and
  images in an HTML file you preview.
- **The release check carries nothing about you.** It is off by default.
  `scripts/update-privacy-contract.test.ts` checks the source on every test run for
  these properties:
  - it runs outside any repository
  - it ignores your Git config and credential helpers
  - it contacts only the project's own upstream, a URL fixed at build time
  - it sends no token or identity flags

---

## 2. On-device "metrics" in the app

Some features and type names say *telemetry*, *metrics* or *stats*. They are
kept on your machine, with the exceptions noted below the table:

| Feature | What it reads | Where it goes |
| --- | --- | --- |
| Host load strip and pressure relief | CPU, memory, swap, thermal and disk pressure | The UI and the local pressure governor |
| Shell command blocks | `OSC 7` / `OSC 133` working directory and exit codes from your terminal | The terminal UI |
| Pulse activity and Coverage | Local `git log`, churn, and coverage reports you generate | The Insights views |
| Agent spend and circuit breakers | Local session failure counts, tool-call rates and cost estimates | Local breakers and the UI |
| Spawn and watch budgets | Counts of processes and watchers Waylode starts | The local log |
| Diagnostics | App version, platform, recent log lines (redacted) | Your clipboard, only when you press **Copy** |

Exceptions:

- **Manvi steward.** It reads the host-load figures every 180 s. When Manvi is in
  cloud mode, a summary of those figures goes to the model Manvi uses. That
  includes Manvi's built-in default when a Claude key is present. It is sent for
  you, not to the project. See
  [PRIVACY.md](PRIVACY.md#1-what-runs-without-a-click-default-on).
- **Remote control (Labs, off by default).** With it on, terminal command blocks
  and agent activity can reach your paired session through the relay.

---

## 3. Check it yourself

```bash
bun run test -- scripts/update-privacy-contract.test.ts
```

```bash
rg -i -w 'sentry|posthog|mixpanel|amplitude|datadog|bugsnag|opentelemetry|@segment' package.json bun.lock src-tauri/Cargo.toml src-tauri/Cargo.lock
```

The only expected match is `@opentelemetry/api`, listed in `bun.lock` as an
optional peer of the test runner (vitest). It is not installed and not part of the
app.

---

## 4. If crash reporting is added

Crash reports and performance logs may be added in a later release. They would
be used only to find and fix bugs. If they are added:

- **Off until you turn it on.** Crash and performance reporting is opt-in: the
  app sends nothing until you enable it, and you can turn it off again at any
  time.
- **Privacy is part of the feature.** Reports carry what is needed to find a
  fault, not your work: no source code, diffs, file contents or credentials.
- **Documented before it ships.** This notice and [PRIVACY.md](PRIVACY.md) are
  updated in the release that adds it, saying what a report contains, where it
  is sent, how long it is kept, and how to turn it off.

See also: [Privacy notice](PRIVACY.md) · [Security model](docs/SECURITY.md)
