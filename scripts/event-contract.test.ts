import { readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { DOM_EVENTS, TAURI_EVENTS } from "../src/lib/events";

/**
 * Rust emits events by name; the frontend listens by name. Nothing checks that
 * the two agree, and a mismatch is silent in both directions: an emit nobody
 * hears looks like a working feature that never fires — the watcher would
 * announce every filesystem change into the void and the app would simply
 * never refresh — and a listener for an event nobody sends waits forever.
 *
 * Neither produces an error, a warning, or a failing type check.
 */
const ROOT = fileURLToPath(new URL("..", import.meta.url));

function filesUnder(dir: string, exts: string[]): string[] {
  return readdirSync(dir).flatMap((entry) => {
    const full = path.join(dir, entry);
    if (statSync(full).isDirectory()) return filesUnder(full, exts);
    return exts.some((e) => entry.endsWith(e)) ? [full] : [];
  });
}

const rustSource = filesUnder(path.join(ROOT, "src-tauri", "src"), [".rs"])
  .map((f) => readFileSync(f, "utf8"))
  .join("\n");

// The whole frontend, not just src/lib: the watcher listener lives in App.svelte.
const EVENTS_MODULE_PATH = path.join(ROOT, "src", "lib", "events.ts");
const frontendFiles = filesUnder(path.join(ROOT, "src"), [".ts", ".svelte"]);
const frontendProdFiles = frontendFiles.filter((f) => !f.endsWith(".test.ts"));
const frontendProdSource = frontendProdFiles.map((f) => readFileSync(f, "utf8")).join("\n");
// Exclude src/lib/events.ts so declarations in the shared constants module
// cannot satisfy production listener checks on their own.
const frontendProdListenerSource = frontendProdFiles
  .filter((f) => f !== EVENTS_MODULE_PATH)
  .map((f) => readFileSync(f, "utf8"))
  .join("\n");

/** Event names Rust emits, from `.emit("name"`, `.emit_to(target, "name"`, and EVENT constants. */
function emittedEvents(): string[] {
  const names = new Set<string>();
  for (const m of rustSource.matchAll(/\.emit\(\s*"([a-z][a-z0-9:-]*)"/g)) {
    names.add(m[1]);
  }
  for (const m of rustSource.matchAll(/\.emit_to\(\s*[^,]+,\s*"([a-z][a-z0-9:-]*)"/g)) {
    names.add(m[1]);
  }
  for (const m of rustSource.matchAll(
    /const [A-Z_]*EVENT[A-Z_]*: &str = "([a-z][a-z0-9:-]*)"/g,
  )) {
    names.add(m[1]);
  }
  return [...names].sort();
}

/**
 * Tauri event names subscribed to by production frontend `listen(...)` calls.
 * Resolves direct string literals, `TAURI_EVENTS.*` members, and constant aliases
 * (e.g. `export const ATTENTION_EVENT = TAURI_EVENTS.SESSION_ATTENTION`), while
 * excluding `src/lib/events.ts` so unused declarations cannot satisfy the check.
 */
function listenedEvents(): Set<string> {
  const tauriEventsByKey = TAURI_EVENTS as Record<string, string>;
  const aliases = new Map<string, string>();
  for (const m of frontendProdListenerSource.matchAll(
    /\bconst\s+([A-Z][A-Z0-9_]*)\s*(?::[^=]+)?=\s*(?:"([a-z][a-z0-9:-]*)"|'([a-z][a-z0-9:-]*)'|TAURI_EVENTS\.([A-Z0-9_]+))\s*;/g,
  )) {
    const [, name, dbl, sgl, key] = m;
    const resolved = dbl ?? sgl ?? (key ? tauriEventsByKey[key] : undefined);
    if (resolved) aliases.set(name, resolved);
  }

  const names = new Set<string>();
  for (const m of frontendProdListenerSource.matchAll(
    /\b(?:deps\.)?(?:listen|listenFn|boundedListen)(?:<[^>]+>)?\(\s*(?:"([a-z][a-z0-9:-]*)"|'([a-z][a-z0-9:-]*)'|TAURI_EVENTS\.([A-Z0-9_]+)|([A-Z][A-Z0-9_]*))\s*,/g,
  )) {
    const [, dbl, sgl, key, alias] = m;
    const resolved = dbl ?? sgl ?? (key ? tauriEventsByKey[key] : alias ? aliases.get(alias) : undefined);
    if (resolved) names.add(resolved);
  }
  return names;
}

/** Internal DOM CustomEvent names referenced in frontend production code. */
function domCustomEvents(): string[] {
  const names = new Set<string>(Object.values(DOM_EVENTS));
  for (const m of frontendProdSource.matchAll(
    /(?:new CustomEvent|(?:add|remove)EventListener|dispatchWindowEvent|\bdispatch)\(\s*["']([a-z][a-z0-9:-]*)["']/g,
  )) {
    names.add(m[1]);
  }
  return [...names].sort();
}

/**
 * Events Rust emits for a listener in the same process, never the frontend.
 * Each names the one file allowed to emit it, so an allowance cannot quietly
 * become a production emit nobody hears.
 */
const PROCESS_LOCAL: Record<string, string> = {
  // Session output travels on a per-session Channel. `OutputSink::events` re-emits
  // it as this event so the tests and benches that count messages can listen.
  "terminal-output": "src-tauri/src/terminal/sink.rs",
};

describe("cross-language event contract", () => {
  const emitted = emittedEvents();
  const listened = listenedEvents();

  for (const [event, owner] of Object.entries(PROCESS_LOCAL)) {
    it(`"${event}" is emitted only by ${owner}`, () => {
      const emitters = filesUnder(path.join(ROOT, "src-tauri", "src"), [".rs"])
        .filter((f) => {
          const src = readFileSync(f, "utf8");
          return (
            new RegExp(`\\.emit\\(\\s*"${event}"`).test(src) ||
            new RegExp(`\\.emit_to\\(\\s*[^,]+,\\s*"${event}"`).test(src)
          );
        })
        .map((f) => path.relative(ROOT, f).split(path.sep).join("/"));
      expect(emitters).toEqual([owner]);
    });
  }

  it("found the events to check", () => {
    // A regex that silently matched nothing would make this suite vacuous.
    expect(emitted.length).toBeGreaterThanOrEqual(5);
    expect(emitted).toContain("repo-changed");
    expect(emitted).toContain("waylode:mods-changed");
    for (const event of Object.values(TAURI_EVENTS)) {
      expect(emitted).toContain(event);
      expect(listened.has(event)).toBe(true);
    }
  });

  it("rejects legacy gitpulse- or gitpulse: prefixes on internal Rust and DOM events", () => {
    const legacyRustEvents = emitted.filter((name) => /^gitpulse[-:]/.test(name));
    expect(legacyRustEvents).toEqual([]);

    const legacyTauriConstants = Object.values(TAURI_EVENTS).filter((name) =>
      /^gitpulse[-:]/.test(name),
    );
    expect(legacyTauriConstants).toEqual([]);

    const legacyDomEvents = domCustomEvents().filter((name) => /^gitpulse[-:]/.test(name));
    expect(legacyDomEvents).toEqual([]);
  });

  for (const event of emitted.filter((name) => !(name in PROCESS_LOCAL))) {
    it(`"${event}" is listened for somewhere in the frontend`, () => {
      expect(
        listened.has(event),
        `Rust emits "${event}" and no production frontend listen(...) registration subscribes to it`,
      ).toBe(true);
    });
  }

  it("every event emitted through a named constant is also emitted somewhere", () => {
    // A constant defined and never emitted is a listener contract with no
    // producer — the mirror of the case above.
    for (const m of rustSource.matchAll(
      /const ([A-Z_]*EVENT[A-Z_]*): &str = "([a-z][a-z0-9:-]*)"/g,
    )) {
      const [, constName, value] = m;
      const usedByName = new RegExp(`\\b${constName}\\b`, "g");
      const uses = [...rustSource.matchAll(usedByName)].length;
      expect(uses, `${constName} ("${value}") is defined but never used`).toBeGreaterThan(1);
    }
  });
});
