# Shared contracts

Three products — **GitPulse**, **DevCouncil**, **Manvi** — share five
artifacts. Each artifact has exactly **one canonical owner**. Everyone else
links, execs, or speaks the versioned contract in this directory.

**DevCouncil** is the component and module layer. **Manvi** wraps those
components into a harness. **GitPulse** uses Manvi for policy, workbench, and
agent hosting, and DevCouncil modules for code intelligence and related
analysis. Modules stay independently versioned: a host can update one, or take
only a subset.

This directory is the source of truth. GitPulse and Manvi carry *vendored
copies*, and each compares its copy against this directory, not only against
its own `CHECKSUMS` (see Vendoring). Paths below are relative to the DevCouncil
repository unless prefixed with another repository's name; a test holds every
cited DevCouncil path to a file that exists.

---

## Ownership

| Artifact | Canonical owner | Contract here |
|---|---|---|
| Policy verdict | **DevCouncil** — `backend/go_orchestrator/policy/decision.go`, `backend/go_orchestrator/gate/gate.go`; Manvi serves it (`manvi serve`) | `verdict.schema.json`, `verdict.cases.json` |
| Ledger event | **GitPulse** — `GitPulse/src-tauri/src/ledger/mod.rs`; it owns the resident watcher and the UI | `event.schema.json` |
| Task + lease store | **DevCouncil** — `rust/dc-store/src/schema.rs` owns the DDL; `rust/dc-store/src/bin/dcstore.rs` owns the stdio wire contract; Manvi builds it through a symlink | `lease.schema.md`, `dcstore.stdio.v1.schema.json` |
| Code graph | **DevCouncil** — `rust/devmap-store/src/schema.rs` (`MIN_READER_SCHEMA_VERSION`), `rust/devmap-cli/src/stdio_schema_tests.rs` | `devmap.stdio.v1.schema.json` |
| Graph completeness | **DevCouncil** — `rust/devmap-extract/src/completeness.rs`, `backend/go_orchestrator/dc/devmap/completeness.go` | `completeness.schema.json` |
| Verification gates | **DevCouncil** — `rust/dc-verify/src/lib.rs`, `rust/dc-verify/src/bin/dcverify.rs`; Manvi runs it | `dcverify.stdio.v1.schema.json` |
| Code search | **DevCouncil** — `rust/dc-grep/src/lib.rs`, `rust/dc-grep/src/bin/dcgrep.rs` | `dcgrep.stdio.v1.schema.json` |

Owning an artifact means: the owner's source is authoritative, the owner's
change lands first, and every consumer's copy is checked against it by a test
that reads the owner's actual source — never a transcription of it.

---

## Versioning

- Schemas are **versioned and additive-only**. Within v1 you may add an
  optional field. You may not remove a field, narrow a type, add a required
  field, or change what an existing value means.
- A breaking change requires a **new version file** (`verdict.schema.v2.json`)
  consumed side by side. Consumers migrate independently; the old version is
  removed only when no consumer reads it.
- `schema_version` travels **inside** the payload for ledger events, so a
  reader that does not recognise a version can degrade rather than guess.

### What "degrade" means here

A consumer that meets a value it does not recognise must render it as
*unknown*, never as the nearest known value, and never silently drop it. The
one rule this whole directory exists to protect:

> **A check that could not run must never render the same as a check that ran
> and passed.**

It has a mirror, found while validating this contract, that matters just as
much:

> **A check that ran and *failed* must never render as one that passed.**

Both are why `verdict.schema.json` carries `grant_id`, `demoted`, `widened`
and `degraded` as separate fields rather than collapsing them into `action`.
An `allow` says only that the operation may proceed. It does not say the rules
passed.

---

## Redaction

`argv_json` and `detail_json` on a ledger event carry command lines and
per-action payloads. Both are **redacted at write time, before insert** —
never at display time.

Display-time redaction protects the screen and nothing else: the secret is
already on disk, in a file that gets backed up, synced, and read by every
future consumer including ones that do not know to redact. Write-time
redaction is the only kind that bounds the blast radius.

The credential patterns are DevCouncil's, in `rust/dc-redact/src/lib.rs` (split out
of `dc-verify` so a consumer can link the table without the verifier). They
are reused rather than reimplemented, for the ordinary reason: two copies of a
secret-detection regex means one of them is out of date and nobody knows which.

---

## Layout

```
contracts/
  README.md                        this file
  verdict.schema.json              the wire shape of a policy decision
  verdict.cases.json               generated parity fixture, 65 cases
  event.schema.json                the ledger event
  lease.schema.md                  state.sqlite tables, as implemented
  dcgrep.stdio.v1.schema.json      Draft 2020-12 stdio wire contract for dcgrep
  dcstore.stdio.v1.schema.json     Draft 2020-12 stdio wire contract for dcstore (incl. serve framing mismatch)
  dcverify.stdio.v1.schema.json    Draft 2020-12 stdio wire contract for dcverify
  devmap.stdio.v1.schema.json      Draft 2020-12 stdio wire contract for devmap --json
  completeness.schema.json         unified graph-query completeness envelope
  CHECKSUMS                        sha256 of each contract file
  tools/
    generate_verdict_cases.py      regenerates verdict.cases.json
```

The four `*.stdio.v1.schema.json` files are generated directly from the Rust
wire types (via `schemars`) and mirrored byte-for-byte under
`protocols/<component>/stdio.v1.schema.json`. Regenerate them with
`DC_UPDATE_SCHEMA=1 cargo test` in `rust/` whenever a v1 wire type grows an
additive optional field.

## Vendoring

GitPulse and Manvi each carry a copy under `contracts/`. After changing a
contract here, regenerate `CHECKSUMS`: the Go test that verifies it fails on the
change and prints the replacement file.

```bash
go -C backend/go_orchestrator test ./policy -run TestContractChecksums -count=1
```

Every regular, non-hidden file in this directory other than `CHECKSUMS` is a
contract file; `tools/` is not.

Then copy the directory into each consumer and run its contract tests. Each
consumer verifies two things independently:

1. **Its vendored copy matches `CHECKSUMS`** — nobody edited the local copy.
2. **Its own serializer matches the contract** — derived from that repo's type
   system, not from a hand-written list.

The second check is the one that catches real drift. The first only catches
someone editing a vendored file instead of the source.
