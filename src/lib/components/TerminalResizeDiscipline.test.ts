import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const session = readFileSync(join(here, "TerminalSession.svelte"), "utf8");
const panel = readFileSync(join(here, "TerminalPanel.svelte"), "utf8");

/**
 * The scheduler's own behaviour is in `terminal/fitSchedule.hold.test.ts`; the
 * browser harness (`harness/terminal.html`, "Trailing-edge discipline") measures
 * the PTY resizes on the real components. These pin the wiring that connects
 * the two.
 */
describe("TerminalSession: gestures resize the PTY once, after they settle", () => {
  it("treats the native window's live-resize like a drag", () => {
    expect(session).toContain('window.addEventListener("resize", onWindowResize)');
    expect(session).toContain('window.removeEventListener("resize", onWindowResize)');
    expect(session).toContain('fits.hold("window-resize", FIT_WINDOW_SETTLE_MS)');
  });

  it("fits a font change trailing, not once per slider step", () => {
    const body = session.slice(session.indexOf("function refitAfterMetricsChange"), session.indexOf("function launcherConfig"));
    expect(body).toContain("fits.hold(cause, FIT_FONT_SETTLE_MS)");
    expect(body).not.toContain("fits.settle(");
  });

  it("lets the panel hold every pane's fits before an unzoom", () => {
    expect(session).toMatch(/export function holdFits\(cause: ResizeCause\) \{\s*fits\.hold\(cause, FIT_UNZOOM_SETTLE_MS\);/);
  });
});

describe("TerminalPanel: unzoom and sash drags", () => {
  it("tells every session to hold its fits when the zoom ends, once per change", () => {
    const at = panel.indexOf("let lastZoomedPaneId");
    expect(at).toBeGreaterThan(-1);
    const body = panel.slice(at, at + 700);
    expect(body).toContain("lastZoomedPaneId !== null && zoomed === null");
    expect(body).toContain('session?.holdFits("unzoom")');
  });

  it("coalesces sash pointermoves onto frames and applies the last one on release", () => {
    const body = panel.slice(panel.indexOf("function startSashDrag"), panel.indexOf("function handleSashKeydown"));
    expect(body).toContain("createMoveCoalescer");
    expect(body).toContain("moves.push(");
    expect(body.indexOf("moves.flush()")).toBeLessThan(body.indexOf("sashDragging = false"));
    // No measurement in the pointermove handler itself.
    const onMove = body.slice(body.indexOf("const onMove"), body.indexOf("const finish"));
    expect(onMove).not.toContain("getBoundingClientRect");
  });
});
