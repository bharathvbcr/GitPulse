# Where this crate comes from

Two MIT-licensed projects are in it. The rest is original to this repository.

## Tern

- https://github.com/stencil-hq/tern, commit `fa39da5337ec680a89fcbcd90930bcf2ba0d3d9f`, directory `lib/term/src`
- Copyright (c) 2026 Stencil Labs, Inc.

Tern gave the storage and the shape of the fast paths. Little is copied line for line: xterm.js's
behaviour, one thread and stable Rust asked for other code around the same ideas.

| File here | From Tern |
| --- | --- |
| `cell.rs` | `cell.rs`: three packed style words, null cells apart from spaces |
| `pack.rs`, `history.rs` | `screen/pack.rs`, `screen/scrollback.rs`: rows packed once on leaving the screen, pages of rows. The row format is our own |
| `parser.rs` | `parser.rs`: text in runs, whole CSI sequences in one loop |
| `print.rs`, `screen.rs`, `edit.rs` | `screen.rs`, `screen/print.rs` and `screen/edit.rs`: run printing, row rotation |
| `dispatch.rs`, `sgr.rs` | `screen/csi.rs`, `screen/sgr.rs`: packed sequence keys, the short paths of SGR |
| `resize.rs` | `reflow.rs`, `screen/resize.rs`: reflow streaming from the old history into a new one |
| `links.rs`, `selection.rs`, `input.rs` | `screen/links.rs`, `screen/selection.rs`, `keys.rs`, `mouse.rs` |

Left out: pty, shell integration, surfaces, lens, prompt bar, graphics, drag and drop, transfer, kitten,
notifications, status, resume, completion, snapshots, packer threads and LZ4, i18n, tmux control,
elision and folding, and everything that needs unstable Rust, a clock or a thread.

## xterm.js

- https://github.com/xtermjs/xterm.js, version 6.1.0-beta.340, as in `node_modules/@xterm`

This crate replaces xterm.js and does what it does. The rules, and in places the arithmetic, of these files
were written from its TypeScript:

| File here | From xterm.js |
| --- | --- |
| `parser.rs` | `common/parser/EscapeSequenceParser.ts` (states and transitions) |
| `print.rs`, `edit.rs`, `dispatch.rs`, `sgr.rs` | `common/InputHandler.ts`, `common/buffer/BufferLine.ts` |
| `resize.rs` | `common/buffer/Buffer.ts`, `common/buffer/BufferReflow.ts` |
| `charset.rs` | `common/data/Charsets.ts` (tables) |
| `colors.rs` | `common/input/XParseColor.ts`, `common/Color.ts` |
| `input.rs` | `common/input/Keyboard.ts`, `common/services/MouseStateService.ts`, `browser/Clipboard.ts` |
| `search.rs` | `@xterm/addon-search` (order of matches) |

## Licences

Both are under the MIT licence.

Tern: Copyright (c) 2026 Stencil Labs, Inc.

xterm.js: Copyright (c) 2017-2019, The xterm.js authors (https://github.com/xtermjs/xterm.js);
Copyright (c) 2014-2016, SourceLair Private Company (https://www.sourcelair.com);
Copyright (c) 2012-2013, Christopher Jeffrey (https://github.com/chjj/)

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
