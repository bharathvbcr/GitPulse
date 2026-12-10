import {
  ADDON_FIT_JS,
  ADDON_UNICODE11_JS,
  XTERM_CSS,
  XTERM_JS,
} from "./xtermBundle.generated";

/** Hard in-memory scrollback cap for the mobile quarantined xterm viewport. */
export const XTERM_SCROLLBACK_LIMIT = 2000;

/** Strict offline Content-Security-Policy blocking all network/remote requests. */
export const QUARANTINED_PTY_CSP =
  "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline';";

function escapeInlineScript(js: string): string {
  return js.replace(/<\/(script)/gi, "<\\/$1");
}

function escapeInlineStyle(css: string): string {
  return css.replace(/<\/(style)/gi, "<\\/$1");
}

/**
 * Builds the self-contained, strictly offline HTML document for the quarantined
 * mobile PTY WebView (Opus P0-7).
 *
 * Security & rendering invariants:
 * - Strict CSP (`default-src 'none'`; zero external network requests).
 * - Embeds `@xterm/xterm`, `@xterm/addon-fit`, and `@xterm/addon-unicode11` offline.
 * - Caps `scrollback` at 2,000 lines.
 * - Decodes base64 chunks into raw `Uint8Array` bytes and passes them directly to
 *   `terminal.write(bytes)` so multi-byte UTF-8 and split ANSI sequences never corrupt.
 * - Pauses auto-scroll when the user scrolls up and displays a "Jump to bottom" button.
 */
export function buildQuarantinedXtermHtml(): string {
  const safeCss = escapeInlineStyle(XTERM_CSS);
  const safeXtermJs = escapeInlineScript(XTERM_JS);
  const safeFitJs = escapeInlineScript(ADDON_FIT_JS);
  const safeUnicodeJs = escapeInlineScript(ADDON_UNICODE11_JS);

  return `<!doctype html>
<html>
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0, maximum-scale=1.0, user-scalable=no" />
    <meta http-equiv="Content-Security-Policy" content="${QUARANTINED_PTY_CSP}" />
    <style>${safeCss}</style>
    <style>
      html, body {
        margin: 0;
        padding: 0;
        width: 100%;
        height: 100%;
        overflow: hidden;
        background: #020617;
        color: #e2e8f0;
        -webkit-text-size-adjust: 100%;
      }
      #terminal {
        width: 100%;
        height: 100%;
        box-sizing: border-box;
        padding: 6px;
      }
      .xterm-viewport {
        overflow-y: auto !important;
        -webkit-overflow-scrolling: touch;
      }
      #jump-bottom-btn {
        position: fixed;
        right: 12px;
        bottom: 12px;
        z-index: 20;
        display: none;
        align-items: center;
        gap: 6px;
        padding: 7px 12px;
        border-radius: 999px;
        border: 1px solid #334155;
        background: rgba(15, 23, 42, 0.94);
        color: #f8fafc;
        font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
        font-size: 12px;
        font-weight: 700;
        cursor: pointer;
        box-shadow: 0 4px 12px rgba(0, 0, 0, 0.45);
      }
      #jump-bottom-btn.visible {
        display: inline-flex;
      }
    </style>
  </head>
  <body>
    <div id="terminal"></div>
    <button id="jump-bottom-btn" type="button" aria-label="Jump to bottom">↓ Jump to bottom</button>
    <script>${safeXtermJs}</script>
    <script>${safeFitJs}</script>
    <script>${safeUnicodeJs}</script>
    <script>
      (function () {
        var B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        var LUT = new Int16Array(128);
        for (var i = 0; i < 128; i++) LUT[i] = -1;
        for (var j = 0; j < B64.length; j++) LUT[B64.charCodeAt(j)] = j;

        function decodeBase64ToBytes(b64) {
          if (!b64 || typeof b64 !== "string") return new Uint8Array(0);
          var clean = b64.replace(/[\\r\\n\\t ]+/g, "");
          if (clean.length === 0) return new Uint8Array(0);
          var pad = clean.endsWith("==") ? 2 : clean.endsWith("=") ? 1 : 0;
          var outLen = Math.floor((clean.length * 3) / 4) - pad;
          var out = new Uint8Array(outLen);
          var outIdx = 0;
          for (var i = 0; i < clean.length; i += 4) {
            var c0 = clean.charCodeAt(i);
            var c1 = clean.charCodeAt(i + 1);
            var c2 = i + 2 < clean.length ? clean.charCodeAt(i + 2) : 61;
            var c3 = i + 3 < clean.length ? clean.charCodeAt(i + 3) : 61;
            var v0 = c0 < 128 ? LUT[c0] : -1;
            var v1 = c1 < 128 ? LUT[c1] : -1;
            var v2 = c2 === 61 ? 0 : (c2 < 128 ? LUT[c2] : -1);
            var v3 = c3 === 61 ? 0 : (c3 < 128 ? LUT[c3] : -1);
            if (v0 < 0 || v1 < 0 || v2 < 0 || v3 < 0) return new Uint8Array(0);
            var triple = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
            if (outIdx < outLen) out[outIdx++] = (triple >> 16) & 0xff;
            if (outIdx < outLen) out[outIdx++] = (triple >> 8) & 0xff;
            if (outIdx < outLen) out[outIdx++] = triple & 0xff;
          }
          return out;
        }

        function postToNative(msg) {
          if (window.ReactNativeWebView && typeof window.ReactNativeWebView.postMessage === "function") {
            window.ReactNativeWebView.postMessage(JSON.stringify(msg));
          }
        }

        var TerminalCtor = window.Terminal;
        var FitAddonCtor = window.FitAddon && (window.FitAddon.FitAddon || window.FitAddon);
        var Unicode11Ctor = window.Unicode11Addon && (window.Unicode11Addon.Unicode11Addon || window.Unicode11Addon);

        var term = new TerminalCtor({
          scrollback: ${XTERM_SCROLLBACK_LIMIT},
          allowProposedApi: true,
          convertEol: false,
          cursorBlink: false,
          disableStdin: true,
          fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", monospace',
          fontSize: 12,
          lineHeight: 1.25,
          theme: {
            background: "#020617",
            foreground: "#e2e8f0",
            cursor: "#38bdf8",
            selectionBackground: "rgba(56, 189, 248, 0.3)",
            black: "#0f172a",
            red: "#f87171",
            green: "#4ade80",
            yellow: "#facc15",
            blue: "#60a5fa",
            magenta: "#c084fc",
            cyan: "#22d3ee",
            white: "#e2e8f0",
            brightBlack: "#475569",
            brightRed: "#fca5a5",
            brightGreen: "#86efac",
            brightYellow: "#fde047",
            brightBlue: "#93c5fd",
            brightMagenta: "#d8b4fe",
            brightCyan: "#67e8f9",
            brightWhite: "#f8fafc"
          }
        });

        var fitAddon = new FitAddonCtor();
        term.loadAddon(fitAddon);
        if (Unicode11Ctor) {
          var unicode11 = new Unicode11Ctor();
          term.loadAddon(unicode11);
          term.unicode.activeVersion = "11";
        }

        var container = document.getElementById("terminal");
        var jumpBtn = document.getElementById("jump-bottom-btn");
        term.open(container);
        fitAddon.fit();

        var pinnedToBottom = true;
        var lastCols = term.cols;
        var lastRows = term.rows;

        function isAtBottom() {
          var buf = term.buffer && term.buffer.active;
          if (!buf) return true;
          return buf.viewportY >= buf.baseY;
        }

        function updateScrollPinState() {
          var atBottom = isAtBottom();
          pinnedToBottom = atBottom;
          if (atBottom) {
            jumpBtn.classList.remove("visible");
          } else {
            jumpBtn.classList.add("visible");
          }
        }

        term.onScroll(updateScrollPinState);
        var viewportEl = container.querySelector(".xterm-viewport");
        if (viewportEl) {
          viewportEl.addEventListener("scroll", updateScrollPinState, { passive: true });
        }

        jumpBtn.addEventListener("click", function () {
          term.scrollToBottom();
          pinnedToBottom = true;
          jumpBtn.classList.remove("visible");
        });

        function refitAndNotify() {
          fitAddon.fit();
          if (term.cols !== lastCols || term.rows !== lastRows) {
            lastCols = term.cols;
            lastRows = term.rows;
            postToNative({ type: "resize", cols: term.cols, rows: term.rows });
          }
        }

        if (typeof ResizeObserver !== "undefined") {
          var ro = new ResizeObserver(function () {
            refitAndNotify();
          });
          ro.observe(container);
        }
        window.addEventListener("resize", refitAndNotify);

        window.__waylodeDecodeBase64ToBytes = decodeBase64ToBytes;
        window.__waylodeTerminal = term;
        window.__waylodeWriteSnapshot = function (b64) {
          var bytes = decodeBase64ToBytes(b64);
          term.reset();
          if (bytes.length > 0) {
            term.write(bytes, function () {
              term.scrollToBottom();
              pinnedToBottom = true;
              jumpBtn.classList.remove("visible");
            });
          } else {
            pinnedToBottom = true;
            jumpBtn.classList.remove("visible");
          }
        };
        window.__waylodeWriteChunk = function (b64) {
          var bytes = decodeBase64ToBytes(b64);
          if (bytes.length === 0) return;
          var shouldFollow = pinnedToBottom;
          var savedViewportY = term.buffer && term.buffer.active ? term.buffer.active.viewportY : 0;
          term.write(bytes, function () {
            if (shouldFollow) {
              term.scrollToBottom();
              jumpBtn.classList.remove("visible");
            } else {
              term.scrollToLine(savedViewportY);
              updateScrollPinState();
            }
          });
        };
        window.__waylodeFit = refitAndNotify;
        window.__waylodeScrollToBottom = function () {
          term.scrollToBottom();
          pinnedToBottom = true;
          jumpBtn.classList.remove("visible");
        };

        postToNative({ type: "ready", cols: term.cols, rows: term.rows });
      })();
    </script>
  </body>
</html>`;
}
