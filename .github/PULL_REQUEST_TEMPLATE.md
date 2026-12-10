## What this changes

<!-- One or two sentences. What behaviour is different after this PR? -->

Closes #

## Why

<!-- The problem being solved. If this fixes a bug, what was the root cause? -->

## Verification

**Required — every box must be genuinely checked, not assumed:**

- [ ] `bun run ci:local` passes locally.
      <!-- This runs: bun run check, bun run test, bun run build, cargo fmt --check,
           cargo clippy -D warnings, cargo test. If you ran the pieces separately,
           say so below rather than ticking this. -->
- [ ] `bun run check:ipc` reports zero drift.
      <!-- Only meaningful if you added, removed, or renamed a cmd_* handler,
           but it is cheap and it is what CI runs. -->
- [ ] I manually exercised the change in `bun run tauri dev`.

**If this is a bug fix:**

- [ ] I added a test that **fails against the unfixed code** and passes now.
      <!-- Not "a test exists nearby" — a test that would have caught this bug. -->

**If this changes an IPC payload shape:**

- [ ] The Rust struct and the TypeScript interface agree field for field.
- [ ] `bun run check:types` passes.

**If this changes versioned manifests:**

- [ ] `bun run check:release` passes (`package.json`,
      `tauri.conf.json`, `Cargo.toml`, and `Cargo.lock` all name one version).

**Documentation:**

- [ ] User-visible behaviour is reflected in the README or `docs/`.
- [ ] New public Rust items and non-obvious TypeScript functions carry doc comments
      explaining *why*, not just *what*.
- [ ] No new dependency — or, if there is one, it is named below with justification.

## Bounty claim (optional)

<!-- Complete this section only if this PR resolves a `bounty:eligible` issue.
     Do NOT paste API tokens, billing emails, or private account identifiers here;
     awards bind automatically to your numeric GitHub account ID (`gh:<digits>`).
     Rules: CONTRIBUTING.md#early-tester-bounty-program -->

- [ ] This PR links a `bounty:eligible` issue above using `Closes #<number>`.
- [ ] Every commit carries a DCO 1.1 `Signed-off-by:` trailer (`git commit -s`).
- [ ] I understand awarded credits are strictly scoped to the Manvi harness AWS Bedrock pool and sandboxed agent VMs under hard spend caps, with zero cash payouts.

## Anything reviewers should look at closely?

<!-- Trade-offs you made, alternatives you rejected, parts you are unsure about.
     "Nothing" is a valid answer. Flagging a weak spot is not a mark against the PR;
     it is the fastest route to a useful review. -->

## Screenshots or recordings

<!-- Required for visual changes. Before/after is ideal. Delete if not applicable. -->
