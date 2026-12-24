<!--
SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
SPDX-License-Identifier: MIT OR Apache-2.0
-->

# What xterm.js 6.1.0-beta.340 does

The parity oracle for any engine that replaces it. Paths are under `node_modules/@xterm/xterm/src/common/`; **IH** is `InputHandler.ts`, **ESP** `parser/EscapeSequenceParser.ts`, **Buf** `buffer/Buffer.ts`, **BL** `buffer/BufferLine.ts`, **CBT** `../browser/CoreBrowserTerminal.ts`. **[R]** was run on the real package headless with Unicode 11 active; the rest was read from source. "App config" is what `TerminalSession.svelte:1448` passes: `cursorBlink: true`, no `windowOptions`, no `vtExtensions`, reflow of the cursor line off.

## Parser
- UTF-8 is decoded before the state machine (`input/TextDecoder.ts:121`). Invalid bytes vanish: no U+FFFD, and raw 0x80-0x9F are not C1 [R]. C1 controls arrive as `C2 80`..`C2 9F`. U+FEFF is dropped (:293); U+00AD is dropped by print (IH:547) [R].
- **Results depend on how output is cut.** The `ESC [` fast path (ESP:695) needs a third byte in the same chunk and falls out into CSI_PARAM (ESP:743). `ESC [ BEL ? 25 l` fed whole does nothing; fed a byte at a time it hides the cursor [R]. Test an engine against the byte-at-a-time result.
- 32 parameters, 32 subparameters, values clamp at 2^31-1 (`parser/Params.ts:11,78`). CAN and SUB abort any sequence and print nothing [R]. In most non-ground states a character >= U+00A0 is an error that returns to ground and is swallowed (ESP:116) [R].
- OSC, DCS and APC payloads over 10,000,000 UTF-16 units are dropped whole (`parser/Constants.ts:67`).

## Printing and width
- Pending wrap is `x == cols`. LF steps x back to the last column (IH:742); CR sets 0; most cursor moves clamp it. CPR reports it as column cols+1 [R].
- Widths are the addon's table (`addon-unicode11/src/UnicodeV11.ts:213`). A zero-width character joins the previous printed character, any number of them. With nothing to join (after a control, ESC or CSI) it takes its **own cell of width 0 and moves the cursor one column** [R]. No ZWJ, VS16 or flag clustering (:222).
- Overwriting half of a wide character blanks the other half with the current pen [R]. A wide character that does not fit leaves a null cell and wraps; with DECAWM off it is discarded, cursor at the last column [R].
- Null (code 0, width 1) and space are different cells: trimming and reflow look at content only, not colour (BL:532).
- REP repeats only straight after a printed character; any sequence in between, SGR included, cancels it (IH:1655) [R]. A huge count allocates `length * count` words (IH:1666): bound it.
- Minimum size is 2 columns by 1 row (`services/BufferService.ts:14`) [R].

## SGR and links
- SGR 0 keeps the OSC 8 link (IH:2507) [R]. A linked cell reports underline style 5, dashed (`buffer/AttributeData.ts:154`) [R].
- SGR 59 stores RGB ffffff rather than "default", so a later underline is white (IH:2710) [R]. SGR 58 alone has no effect without an underline style or a link.
- OSC 8 without `id=` makes a new link every time; with it, the same id and URI share one (IH:3110, `services/OscLinkService.ts`).

## Erase and scroll
- Erase fills with the background colour only, no other attribute (IH:3442) [R]. So do LF, RI, IL, DL, SU. **`CSI T` fills with the default background** (IH:1486) [R].
- ED 2 does not push the screen into history [R]. ED 3 drops history only. DECSED and DECSEL (`CSI ? J`, `K`) skip DECSCA cells.
- **ED 1 bug:** with the cursor in the last column it clears the wrap flag of absolute row `y+1`, a history row, instead of screen row `y+1` (IH:1249) [R].
- LF at the bottom of a region starting at row 0 adds to history even when the region ends above the last row [R]. `CSI S` never adds to history (IH:1465) [R].
- DECSTBM moves the cursor home and is ignored unless bottom > top (IH:2891).

## Cursor save, reset, alternate screen
- DECSC stores the row counted from the top of history: until history is full, DECRC after n scrolls lands n rows higher (IH:2995, 3017) [R]. It restores only the fg and bg words, not link or underline colour.
- DECSTR (IH:2817) resets region, pen, charsets and modes. RIS leaves a hidden cursor hidden [R].
- `?47`, `?1047` and `?1049` all blank the alternate screen on leaving (`buffer/BufferSet.ts:82`) [R] and carry the cursor across both ways [R]; only 1049 saves and restores it (IH:2017, 2263). The alternate screen's own DECSC survives leaving [R].

## Resize and reflow
- History grows and shrinks at the top: adding rows pulls history back [R]; removing rows drops blank rows below the cursor first, then pushes into history (Buf:165).
- Only the normal screen reflows (Buf:315). **The wrapped line holding the cursor is skipped** in both directions (Buf:391, `buffer/BufferReflow.ts:45`), so narrowing truncates it: `abcdef` at 6 to 3 columns keeps `abc` [R].
- The alternate screen is never truncated: cells beyond a narrower width stay and come back when it widens (Buf:263) [R].
- Row length for reflow is the last cell with content; a null last cell before a wide character is not counted (`BufferReflow.ts:215`).

## Markers (what OSC 133 blocks use; Buf:642)
- A marker follows its row through scrolling and narrowing [R], and is disposed when the row is evicted, deleted by IL, DL, SU or SD, wholly cleared by ED [R], or merged into the row above on widening [R]. EL does not dispose it [R]. Of the row deletions only DL was run.
- RI and scrolls inside a region starting below row 0 move rows without moving their markers (`services/BufferService.ts:117`): an xterm inaccuracy, not a target [R: RI].

## Replies (exact bytes)
| Query | Reply | |
|---|---|---|
| `CSI c`, `CSI 0 c` | `ESC [ ? 1 ; 2 c` | IH:1707 [R] |
| `CSI > c` | `ESC [ > 0 ; 276 ; 0 c` | IH:1743 [R] |
| `CSI = c` (DA3) | none | [R] |
| `CSI > q` | `ESC P > \| xterm.js(6.1.0-beta.340) ESC \` | IH:1772 [R] |
| `CSI 5 n`; `6 n`; `? 6 n` | `ESC [ 0 n`; `ESC [ y ; x R`; `ESC [ ? y ; x R` (ignores origin mode) | IH:2744, 2761 [R] |
| `CSI ? m $ p` | `ESC [ ? m ; v $ y`, v = 1 set, 2 reset, 0 unknown. 2026 is known; 1007 and 2031 give 0; 12 gives 1 (`cursorBlink`); 8 gives 3; 67, 1005, 1015 give 4; 1048 gives 1 | IH:2337 [R] |
| `CSI m $ p` | same without `?`: 4 and 20 real, 2 gives 4, 12 gives 3, else 0 | IH:2337 [R] |
| `DCS $ q` | `ESC P 1 $ r ... ESC \`: `m` always `0m`; `r` the region; `SP q` the *option's* style (`1 q` here); `"p` `61;1"p`; `"q` 0 or 1. Else `ESC P 0 $ r ESC \` | IH:3517 [R] |
| `OSC 4;n;?`, `10`, `11`, `12;?` | `ESC ] 4;n;rgb:rrrr/gggg/bbbb ESC \`, always ST even if asked with BEL. Silent until opened in a page | CBT:211 |
| `CSI ? 996 n` | `ESC [ ? 997 ; 1 n` dark, `2` light, by luminance; unasked on theme change while 2031 is set | CBT:261, 526 |
| `CSI ? 1004 h` | at once `ESC [ I` or `ESC [ O` | CBT:1135 [R: `O`] |
| `CSI 14/16/18 t`, `CSI ? u` | **none under app config** | IH:2937, 3579 [R] |

Mode 2026 only delays drawing; the renderer clears it 1000 ms after it first holds back a row (`../browser/services/RenderService.ts:23, 370`).

Where `src/replies.rs` differs today (read 2026-12-21): primary DA is `ESC [ ? 62 ; 22 c`, secondary DA is `ESC [ > 0 ; 10 ; 1 c`, and `CSI 14/16/18 t` are answered.
