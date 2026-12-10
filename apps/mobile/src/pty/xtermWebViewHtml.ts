import {
  XTERM_CSS,
  XTERM_FIT_ADDON_JS,
  XTERM_JS,
  XTERM_UNICODE11_ADDON_JS,
} from "./xtermBundle.generated";

export const DEFAULT_MOBILE_PTY_SCROLLBACK = 5000;

export const STRICT_OFFLINE_PTY_CSP =
  "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline';";

export interface QuarantinedPtyHtmlOptions {
  /** Bounded scrollback buffer in lines (default: 5,000). */
  readonly scrollback?: number;
  /** Terminal font size in px (default: 13). */
  readonly fontSize?: number;
}

export type PtyWebViewInboundMessage =
  | { readonly type: "ready"; readonly rows: number; readonly cols: number }
  | { readonly type: "resize"; readonly rows: number; readonly cols: number };

/**
 * Parses JSON messages emitted by the quarantined xterm.js WebView via
 * `window.ReactNativeWebView.postMessage`. Returns `null` for malformed payloads.
 */
export function parsePtyWebViewMessage(raw: string): PtyWebViewInboundMessage | null {
  try {
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    if (!parsed || typeof parsed !== "object") return null;
    if (parsed.type !== "ready" && parsed.type !== "resize") return null;
    const rows = typeof parsed.rows === "number" ? Math.floor(parsed.rows) : 0;
    const cols = typeof parsed.cols === "number" ? Math.floor(parsed.cols) : 0;
    if (!Number.isFinite(rows) || !Number.isFinite(cols) || rows <= 0 || cols <= 0) {
      return null;
    }
    return { type: parsed.type, rows, cols };
  } catch {
    return null;
  }
}

/**
 * Builds the strict CSP-locked, 100% offline `@xterm/xterm` HTML document for
 * `apps/mobile/app/pty/[sessionKey].tsx`.
 *
 * Security invariants:
 * - `default-src 'none'` blocks all external scripts, stylesheets, images, XHR, WebSockets, and fonts.
 * - All `@xterm/xterm`, `@xterm/addon-fit`, and `@xterm/addon-unicode11` assets are inlined offline.
 * - Incoming base64 PTY chunks are decoded into `Uint8Array` bytes and written via `terminal.write(bytes)`
 *   so split multi-byte UTF-8 sequences and ANSI/VT100 escapes render accurately with bounded scrollback.
 */
export function buildQuarantinedPtyHtml(options: QuarantinedPtyHtmlOptions = {}): string {
  const scrollback = Math.max(100, Math.floor(options.scrollback ?? DEFAULT_MOBILE_PTY_SCROLLBACK));
  const fontSize = Math.max(9, Math.min(24, Math.floor(options.fontSize ?? 13)));

  return `<!doctype html>
<html>
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0, maximum-scale=1.0, user-scalable=no" />
    <meta http-equiv="Content-Security-Policy" content="${STRICT_OFFLINE_PTY_CSP}" />
    <style>${XTERM_CSS}</style>
    <style>
      html, body {
        margin: 0;
        padding: 0;
        width: 100%;
        height: 100%;
        overflow: hidden;
        background: #040e1f;
        color: #d8e3fb;
        -webkit-text-size-adjust: 100%;
      }
      #terminal {
        width: 100%;
        height: 100%;
        padding: 6px 8px;
        box-sizing: border-box;
        background: #040e1f;
      }
      .xterm {
        height: 100%;
      }
      .xterm-viewport::-webkit-scrollbar {
        width: 4px;
      }
      .xterm-viewport::-webkit-scrollbar-thumb {
        background: #2a3548;
        border-radius: 2px;
      }
    </style>
  </head>
  <body>
    <div id="terminal"></div>
    <script>${XTERM_JS}</script>
    <script>${XTERM_FIT_ADDON_JS}</script>
    <script>${XTERM_UNICODE11_ADDON_JS}</script>
    <script>
      (function () {
        var container = document.getElementById('terminal');
        var term = new window.Terminal({
          scrollback: ${scrollback},
          allowProposedApi: true,
          convertEol: false,
          cursorBlink: true,
          cursorStyle: 'block',
          disableStdin: true,
          fontFamily: "'JetBrains Mono', ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace",
          fontSize: ${fontSize},
          lineHeight: 1.35,
          theme: {
            background: '#040e1f',
            foreground: '#d8e3fb',
            cursor: '#38bdf8',
            cursorAccent: '#040e1f',
            selectionBackground: 'rgba(56, 189, 248, 0.28)',
            black: '#081425',
            red: '#f87171',
            green: '#4ade80',
            yellow: '#ffb95f',
            blue: '#38bdf8',
            magenta: '#c084fc',
            cyan: '#67e8f9',
            white: '#d8e3fb',
            brightBlack: '#64748b',
            brightRed: '#fca5a5',
            brightGreen: '#86efac',
            brightYellow: '#ffddb8',
            brightBlue: '#8ed5ff',
            brightMagenta: '#e9d5ff',
            brightCyan: '#a5f3fc',
            brightWhite: '#f8fafc'
          }
        });

        var fitAddon = new window.FitAddon.FitAddon();
        var unicode11Addon = new window.Unicode11Addon.Unicode11Addon();
        term.loadAddon(fitAddon);
        term.loadAddon(unicode11Addon);
        term.unicode.activeVersion = '11';
        term.open(container);

        function postToNative(msg) {
          if (window.ReactNativeWebView && typeof window.ReactNativeWebView.postMessage === 'function') {
            window.ReactNativeWebView.postMessage(JSON.stringify(msg));
          }
        }

        function decodeBase64ToBytes(b64) {
          var binary = atob(b64);
          var len = binary.length;
          var bytes = new Uint8Array(len);
          for (var i = 0; i < len; i++) {
            bytes[i] = binary.charCodeAt(i);
          }
          return bytes;
        }

        var lastRows = 0;
        var lastCols = 0;
        function fitAndNotify(kind) {
          try {
            fitAddon.fit();
          } catch (_) {
            // Ignore transient layout errors before first paint
          }
          var rows = Math.max(1, term.rows || 24);
          var cols = Math.max(1, term.cols || 80);
          if (kind === 'ready' || rows !== lastRows || cols !== lastCols) {
            lastRows = rows;
            lastCols = cols;
            postToNative({ type: kind, rows: rows, cols: cols });
          }
        }

        window.__waylodeTerminal = term;
        window.__waylodeWriteBase64 = function (b64) {
          if (typeof b64 !== 'string' || b64.length === 0) return;
          term.write(decodeBase64ToBytes(b64));
        };
        window.__waylodeReset = function () {
          term.reset();
        };

        var resizeTimer = null;
        function scheduleResize() {
          if (resizeTimer) clearTimeout(resizeTimer);
          resizeTimer = setTimeout(function () {
            fitAndNotify('resize');
          }, 60);
        }

        window.addEventListener('resize', scheduleResize);
        if (typeof ResizeObserver === 'function') {
          var ro = new ResizeObserver(scheduleResize);
          ro.observe(container);
        }

        fitAndNotify('ready');
      })();
    </script>
  </body>
</html>`;
}
