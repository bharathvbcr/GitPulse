# Getting help with Waylode

| You want to | Go to |
| --- | --- |
| Ask how to use Waylode, or why something behaves as it does | [Discussions, Q&A](https://github.com/bharathvbcr/GitPulse/discussions/new?category=q-a) |
| Propose an idea that is not yet a scoped request | [Discussions, Ideas](https://github.com/bharathvbcr/GitPulse/discussions/new?category=ideas) |
| Report a bug | A [bug report](https://github.com/bharathvbcr/GitPulse/issues/new?template=bug_report.yml) |
| Request a scoped feature | A [feature request](https://github.com/bharathvbcr/GitPulse/issues/new?template=feature_request.yml) |
| Ask for a new language, coverage runner or ecosystem | An [adapter request](https://github.com/bharathvbcr/GitPulse/issues/new?template=adapter_request.yml) |
| Report a security vulnerability | **Not in public.** Follow [docs/SECURITY.md](docs/SECURITY.md) and use a [private security advisory](https://github.com/bharathvbcr/GitPulse/security/advisories/new) |
| Report a Code of Conduct problem | [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) |

Before you ask, these answer most questions:

- [Getting started](docs/GETTING_STARTED.md) and [installation](docs/INSTALLATION.md)
- The [documentation index](docs/README.md)
- [Waylode logs](docs/LOGS.md): where the logs are, what they hold, and how to report with them
- [Existing issues](https://github.com/bharathvbcr/GitPulse/issues?q=is%3Aissue) and
  [discussions](https://github.com/bharathvbcr/GitPulse/discussions)

A bug report that names the Waylode version, the platform, what you did, what
you expected and what happened gets a fix sooner. Waylode is maintained by one
person, so replies can take a few days; see [GOVERNANCE.md](GOVERNANCE.md).

## Pseudonymous support bundles & opaque Support ID

You do not need to expose a personal GitHub login, email address, or cloud
account ID to share diagnostics or crash artifacts:

- **Opaque Support ID (`sup_…`):** Waylode Primary generates a random local
  pseudonymous `support_id` and stores it on disk with `0600` permissions —
  completely offline with zero network requests. When signed into opt-in
  Waylode Labs, the same opaque `support_id` is bound to your local Labs
  account state snapshot (`account-state.json`).
- **View, copy, or rotate in Settings:** Open **Settings → Diagnostics** to
  view your `support_id`, copy it in one click, or click **Rotate ID** to
  generate a fresh local token offline and unlink future exports from earlier
  support threads.
- **Export a redacted bundle locally:** Click **Export Redacted Diagnostics
  Bundle** in Settings, or **Export local crash bundle** in the crash dialog
  (no `gh` CLI authentication required). Every exported JSON/ZIP bundle embeds
  your opaque `support_id` and automatically scrubs secrets/credentials, home
  directories and OS usernames, email addresses, and provider-prefixed account
  IDs (`gh:`, `g:`, `oidc:`).
- **Sharing with `gh` CLI is opt-in:** If you choose **Post with my GitHub
  account** in the crash dialog, Waylode warns you that posting through `gh`
  reveals your personal GitHub login. To stay pseudonymous, export the local
  redacted bundle instead and reference only your `support_id`.

