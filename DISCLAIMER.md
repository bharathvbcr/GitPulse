# Disclaimer

**Waylode is in early development. Use it with caution.**

Waylode (formerly GitPulse) is beta software. Features, settings, file formats
and stored data can change between releases, and some parts are unfinished.

## What to expect

- **Each build is tested internally before it is released.** Internal testing
  will not catch everything, so expect some rough edges: bugs, incomplete
  features, and behavior that changes from one release to the next.
- **macOS is the tested platform.** Windows and Linux builds are produced by
  release CI but are not yet tested.
- **Labs features** (remote control, team features and the relay) are previews.
  Until the stable release, the relay runs on temporary domains.

## Use with caution

Waylode runs Git commands, agent CLIs, terminals, hooks and cleanup tasks on
your machine, and it can change repositories and files. Before relying on it:

- Keep backups, and push work you care about to a remote.
- Review changes before you commit, merge, push or clean up, especially changes
  made by agents.
- Grant repository trust only to repositories you trust. A worktree is not a
  sandbox.
- Try it on a repository you can afford to lose before using it on important
  work.

## No warranty

Waylode is provided "as is", without warranty of any kind, under the terms of
the [MIT License](LICENSE-MIT) or the [Apache License, Version 2.0](LICENSE-APACHE),
at your option. Those licenses, not this page, set the legal terms, including
the disclaimer of warranty and the limitation of liability. Nothing here
changes them.

## Reporting problems

Please report bugs through [GitHub issues](https://github.com/bharathvbcr/GitPulse/issues),
and security issues privately as described in
[docs/SECURITY.md](docs/SECURITY.md#2-reporting-a-vulnerability). See
[SUPPORT.md](SUPPORT.md) for other ways to get help.

See also: [Privacy notice](PRIVACY.md) · [Telemetry notice](TELEMETRY.md) ·
[Acknowledgements](ACKNOWLEDGEMENTS.md) · [Third-party licenses](THIRD_PARTY_LICENSES.md)
