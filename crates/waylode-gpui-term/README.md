# `waylode-gpui-term` (Stage 1 Standalone Prototype)

Isolated, non-shipping GPUI (`=0.3.0`) terminal pane prototype built on `waylode-vt` and `waylode-ptyd` (Protocol 6 Unix-socket binary framing), paired with a shared fixture-driven parity harness against `@xterm/xterm`.

## Running the Parity Suite

Both Rust (`crates/waylode-gpui-term`) and TypeScript (`@xterm/xterm`) verify the exact same fixtures in `crates/waylode-gpui-term/fixtures/`:

```bash
# Rust side (waylode-gpui-term + waylode-vt)
cargo test --manifest-path crates/waylode-gpui-term/Cargo.toml

# xterm.js side (@xterm/xterm + Unicode11Addon + Waylode terminal modules)
npx vitest run src/lib/terminal/gpuiParityFixtures.test.ts src/lib/terminal/unicodeWidth.test.ts
```

## Running Interactive Window Mode

Attach directly to a running `waylode-ptyd` Unix socket (no JSON IPC or base64):

```bash
cargo run --manifest-path crates/waylode-gpui-term/Cargo.toml -- \
  --socket /path/to/ptyd-v6.sock --session <SESSION_ID> --agent
```

## Running Repeated Benchmarks

Run 5 repeated agent-style streaming benchmarks and emit a Markdown + JSON spread summary (`min`, `median`, `p95`, `max`, `spread`):

```bash
# Self-contained local Protocol 6 Unix-socket loopback benchmark:
cargo run --manifest-path crates/waylode-gpui-term/Cargo.toml -- \
  --local-pty-bench --bench-runs 5 --agent

# Or against an already-trusted live waylode-ptyd socket:
cargo run --manifest-path crates/waylode-gpui-term/Cargo.toml -- \
  --headless-bench --bench-runs 5 --agent --socket /path/to/ptyd-v6.sock
```

See [`STAGE1_DECISION_MEMO.md`](./STAGE1_DECISION_MEMO.md) for the full balanced Stage 1 assessment.
