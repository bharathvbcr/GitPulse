// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Lets `terminal.html` read a Rust terminal as it reads xterm: the rows on
 * screen, as text in `.xterm-rows > div`, where they are drawn. The engine draws
 * on a canvas, which holds no text a page could read. Harness only: the app has
 * no such copy.
 */
import { RustTerminal } from "../src/lib/terminal/rust/rustTerminal";

function hasRender(events: unknown): events is { render: { on(run: () => void): unknown } } {
  return typeof events === "object" && events !== null && "render" in events;
}

/** The lines, from 1, whose links the engine has been told since this was last emptied: by then it has shown one, or not. */
export const answeredLines: number[] = [];

/** While true, the text here is not read again, so the page knows no more of the engine's rows than the app would. */
export const mirror = { still: false };

export function mirrorRustRows(): void {
  const register = RustTerminal.prototype.registerLinkProvider;
  RustTerminal.prototype.registerLinkProvider = function (this: RustTerminal, provider) {
    return register.call(this, {
      provideLinks: (line, tell) => provider.provideLinks(line, (links) => { tell(links); answeredLines.push(line); }),
    });
  };
  const open = RustTerminal.prototype.open;
  RustTerminal.prototype.open = function (this: RustTerminal, host: HTMLElement) {
    open.call(this, host);
    const rows = document.createElement("div");
    rows.className = "xterm-rows";
    rows.style.cssText = "position:absolute;inset:0;pointer-events:none;color:transparent;white-space:pre";
    this.element.querySelector(".xterm-screen")?.append(rows);
    const pen = document.createElement("canvas").getContext("2d");
    if (!pen) throw new Error("no 2D canvas to measure text with");
    let [busy, again] = [false, false];
    const copy = async () => {
      if (mirror.still) return;
      if (busy) { again = true; return; }
      busy = true;
      do {
        again = false;
        const top = this.buffer.active.viewportY;
        await this.load(top, top + this.rows);
        rows.dataset.top = String(top);
        const { width, height } = this.dimensions.css.cell;
        while (rows.childElementCount > this.rows) rows.lastElementChild?.remove();
        while (rows.childElementCount < this.rows) rows.append(document.createElement("div"));
        [...rows.children].forEach((row, i) => {
          if (!(row instanceof HTMLElement)) return;
          const text = this.buffer.active.getLine(top + i)?.translateToString(true) ?? "";
          if (row.textContent !== text) row.textContent = text;
          row.style.height = row.style.lineHeight = `${height}px`;
          row.style.fontFamily = this.options.fontFamily;
          row.style.fontSize = `${this.options.fontSize}px`;
          // One character, one cell: what the pointer helpers measure must be where the engine draws it.
          pen.font = `${this.options.fontSize}px ${this.options.fontFamily}`;
          row.style.letterSpacing = `${width - pen.measureText("m").width}px`;
          row.style.width = `${width * this.cols}px`;
        });
      } while (again);
      busy = false;
    };
    const events: unknown = Reflect.get(this, "events");
    if (!hasRender(events)) throw new Error("the engine's render event is not where the mirror looks for it");
    events.render.on(() => { void copy(); });
    void copy();
    // The theme the engine was given, where a page can read it: a new one alone changes no row.
    setInterval(() => { rows.style.outlineColor = this.options.theme.background ?? ""; }, 50);
  };
}
