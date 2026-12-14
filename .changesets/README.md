# Structured Changesets

This directory holds structured release entries for **Waylode** (`bharathvbcr/GitPulse`).

When a pull request introduces a user-visible change, add a Markdown file here (for example `.changesets/fix-terminal-paste.md`) with YAML frontmatter:

```markdown
---
bump: patch
section: Fixed
scope: desktop
pr: 123
---

- **Short summary of the change.** One or two sentences describing what changed and why.
```

## Frontmatter fields

- `bump` (required): `major`, `minor`, `patch`, or `beta`.
- `section` (required): Keep a Changelog section — one of `Upgrade`, `Added`, `Changed`, `Deprecated`, `Removed`, `Fixed`, or `Security`.
- `scope` (optional): Component area (`desktop`, `mobile`, `core`, `cli`, `ci`, `docs`, etc.).
- `pr` (optional): Pull request number.

## Release commands

- Preview generated release notes and next version: `bun run changelog:generate -- --dry-run`
- Verify changelog, `docs/RELEASE_NOTES_v*.md`, and `README.md` channel metadata match `package.json`: `bun run check:release-docs`
- Cut a release (bumps all 14 non-fuzz manifests, promotes changesets into `CHANGELOG.md`, and regenerates `docs/RELEASE_NOTES_v*.md` and `README.md`): `bun run release:bump <version> --promote-changelog`
