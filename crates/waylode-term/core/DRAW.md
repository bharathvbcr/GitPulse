# Draw contract: what Rust hands the drawing layer

One owner per fact: Rust decides every cell, colour, glyph slot and pixel offset. The
drawing layer uploads memory and issues draw calls; it never looks at a character.

## Slots, not rows

The frame holds `slots = rows + 2` row slots (one overscan row above, one below). A row
keeps its slot while it stays visible, so scrolling rewrites only the slots of rows that
enter. `slot_row[slot]: i32` is the slot's place on screen: `-1 ..= rows`, where row 0's top edge
is at `offset_px` (`-cell_h < offset_px <= 0`, device pixels, whole device pixels at rest).
`i32::MIN` marks a slot that holds nothing.

Scissor to `rows * cell_h` from the top edge. The slots cover exactly that much at any offset, not
a pane that is taller by part of a cell.

## Instance: 16 bytes, `#[repr(C)]`, little endian

`instances[slot * cols + col]`

| offset | field | meaning |
| --- | --- | --- |
| 0 | `glyph: u32` | bits 0-15 atlas slot (0 = nothing to draw), bit 16 colour glyph (do not tint), bit 17 wide (ink box spans two cells), bits 18-21 `span - 1` (4-bit cell span, 1..=16 cells; 0 = 1 cell, 1 = 2 cells, ..., 7 = 8 cells) |
| 4 | `fg: u32` | RGBA8, R in the low byte |
| 8 | `bg: u32` | RGBA8, premultiplied by nothing; alpha 0 = the pane's own background shows |
| 12 | `deco: u32` | bits 0-2 underline (0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed), bit 3 strikethrough, bit 4 overline, bits 8-31 underline colour RGB |

Selection, search highlights, inverse, dim, invisible and the block cursor's cell are already
resolved into `fg`/`bg`. The trailing cells of a wide character or multi-cell ligature span are instances with `glyph = 0` and the same `fg`, `bg` and `deco`.

Bar, underline and hollow cursors are drawn by the layer from `Cursor { col, row, width_cells, shape, rgba }`, in
row coordinates, under the same `offset_px`. `shape` is 0 none, 1 block (already in the cell), 2 underline, 3 bar, 4 hollow.

## Dirty ranges

`dirty: &[(u32, u32)]`, half-open slot ranges changed since the last frame, merged and ascending. Empty with an
unchanged `offset_px`, `slot_row` and cursor means: draw nothing.

## Atlas

Glyph key: text + bold + italic + wide (or multi-cell ASCII run + bold + italic). Never colour. Rust owns allocation via shelf-packed variable-width rectangles:
every shelf has height `slot_h = cell_h + 2*pad_y` (`pad_y = 2`, `pad_x = ceil(cell_w/2)`), and each glyph takes width `w = span*cell_w + 2*pad_x` (Rust-drawn masks use `w = 2*cell_w + 2*pad_x`). The glyph's first cell starts at (`pad_x`, `pad_y`) inside its rectangle, so ink that leaves its cells is kept.
When the atlas is full it is emptied, `atlas_epoch` increases and every visible row is rebuilt in the same frame.
When one screen needs more glyphs than the atlas holds, the rest of its cells stay blank and `stats().glyphs_dropped`
counts them on every frame until they are gone. Make a builder with a larger `atlas_px`. This one tries again only
once half of the visible rows have changed, so it does not rasterise a screen per frame.

`requests: &[GlyphRequest { slot: u16, flags: u16 (1 bold, 2 italic, 4 wide, 8 mask follows), x: u16, y: u16, w: u16, h: u16, span: u16, _pad: u16, text_off: u32, text_len: u32 }]` with a UTF-8 arena.
Flag 8: Rust drew it (box, block, braille, Powerline): `text_*` then point at `w * h` bytes of coverage. Otherwise the layer
rasterises the text once with the system font into a `w * h` bitmap, uploads it at `(x, y)` in the atlas (recording `(x, y)` for `slot`), and reports `glyph_is_colour(slot)`, so emoji keep their colours.
Serve the requests and report colour glyphs before uploading `dirty`: the report sets bit 16 in the instances of the
dirty rows, and no other row can use a slot requested in this frame.
