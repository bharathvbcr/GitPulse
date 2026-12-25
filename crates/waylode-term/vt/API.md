# waylode-term-vt

The state of a terminal: what program output does to the screen and its history. No window, clock, thread or
I/O. It behaves as the xterm.js it replaces (`tests/differential.ts` compares them); where the code comes from
is in `PROVENANCE.md`.

## Use

```rust
let mut term = Terminal::new(cols, rows, history_rows);
term.set_base_colors(&theme);         // before that, colour queries stay unanswered
term.feed(output);                    // cut anywhere
term.drain_events(|event| ..);        // after every feed: replies go to the program at once
```

`Terminal` implements `waylode_term_core::grid::TermGrid`, from which frames are built.

**Rows** have three names. A `line` counts from the top of the screen and is negative in history. An `index`
counts from the oldest row kept. An absolute row never changes: `absolute - evicted() = index`.
`numbering()` changes whenever an index may name another row than before.

**Events** come in the order things happened. `Osc` carries the payload of OSC 7, 52, 133, 7501 and 7700 as it
came, and the absolute row of the cursor at that moment. Payloads over 64 KiB (1.4 MB for OSC 52) are dropped
whole. The engine never acts on OSC 52: whether a program may use the clipboard is the host's decision.
`Reply` is what this terminal answers; nothing else may answer too. Of titles that follow each other only
the last may come. Events nobody drains are bounded to 32 MiB; what comes after that is lost.

**Anchors** follow a row of the normal screen through scrolling and reflow. Each OSC 133 on the normal screen
makes one. `Event::Anchor` tells when the absolute row changed, or with `None` that the row is gone. The
newest 1024 live.

**Input** (`key`, `mouse`, `paste`, `focus`) only writes bytes and tells whether there were any. Call `focus` on
every change, wanted or not: a program that turns focus reports on is told the state at once.

**Selection** stays on its text while that scrolls. It ends when a column change, the other screen, a reset or
`clear` replaces the rows, and loses the rows that history drops. Searching does not touch it, unlike the
xterm.js addon, which selects what it finds.

**`serialize`** writes output that brings rows, styles, links, cursor, modes and an open prompt (as `OSC 133;B`) back in a new terminal of the
same size. Not kept: the saved cursor, tab stops, character sets, colours set by OSC 4 and 10 to 12, and
anchors. The second half of a wide character that lost its first comes back as a blank, since no output
prints one.

## Unlike xterm.js

On purpose, because xterm.js is wrong or a program cannot tell:

- ED 1 ends the wrapping of the row below the cursor's, not of one counted from the top of history.
- SGR 59 takes the underline back to the text's colour instead of white.
- RIS shows the cursor and ends newline mode (SM 20).
- DECRC brings back the underline's kind and colour too.
- While a shell's prompt is open (`OSC 133;A`), its first moves up and down after a new width count the rows of the
  old one, so that it draws its prompt over the first copy (`src/prompt.rs`). `src/lib/terminal/promptRepaint.ts`
  has xterm.js do the same.
- A reflow that history has no room for keeps the newest rows intact, and markers on their rows.
- Markers follow their row when a region below the first row scrolls.
- The alternate screen never has a history, and drops the cells a narrower size hides.
- A link keeps its address when its first row is gone.
- REP repeats at most as often as the screen has cells, or 1024 times.
- The modes `alternate_scroll` reports are not 1007, which xterm.js does not know: it is set while the
  alternate screen is up.

## Tests

```sh
M=crates/waylode-term/vt/Cargo.toml
cargo test --manifest-path $M -- --test-threads=2
cargo build --release --example replay --manifest-path $M
bun crates/waylode-term/vt/tests/differential.ts <target>/release/examples/replay [cases] [seed]
```

## Speed

```sh
cargo run --release --example bench --manifest-path $M -- 5 <files of terminal output>
RUSTFLAGS="-C target-feature=+simd128,+bulk-memory" \
  cargo build --release --target wasm32-unknown-unknown --example bench_wasm --manifest-path $M
cp <target>/wasm32-unknown-unknown/release/examples/bench_wasm.wasm harness/vt.tmp.wasm
bun scripts/term-engine-bench.mjs webkit 9 vt.tmp.wasm 32
```

WebKit's clock has steps of 1 ms, so a round needs tens of MiB: 3 MiB pass in 4 to 12 ms.
