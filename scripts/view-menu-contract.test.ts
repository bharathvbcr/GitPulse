import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { DEFAULT_KEYS } from "../src/lib/stores/keymapStore";
import { terminalTabChord } from "../src/lib/terminal/tabs";
import { terminalViewChord } from "../src/lib/terminal/viewControls";
import { nativeTabMenuId, REGISTERED_VIEWS } from "../src/lib/views/viewRegistry";

/**
 * Every registered view that belongs in a menu must be reachable from the
 * native menu, which needs three separate things on the Rust side: an id
 * constant, a parse arm so the id resolves to an action, and a menu item so
 * the id can ever be emitted.
 *
 * Nothing tied those together, and views went missing twice: `tab-manvi`
 * (noted in nativeActions.ts) and, when this was written, Storage — which had
 * no action at all — and Reflog, which had an action nothing could emit. Both
 * were reachable only through the command palette, which is not where a user
 * looks for a view.
 *
 * viewRegistry exports `nativeTabMenuId` to derive these ids "so a new view
 * cannot be missed", but nothing called it: the Rust ids are hand-written
 * constants. This asserts the correspondence the helper implied.
 */
const actions = readFileSync(new URL("../src-tauri/src/desktop/actions.rs", import.meta.url), "utf8");
const menu = readFileSync(new URL("../src-tauri/src/desktop/menu.rs", import.meta.url), "utf8");

/**
 * Every registered view: the View menu offers all of them.
 *
 * This used to filter on `menuGroup`, back when the header folded most views
 * into dropdowns and the field said which one. The header is four tabs now
 * and the field is gone, which makes the rule simpler and stronger — there is
 * no longer a way for a view to be registered and yet absent from the native
 * menu by construction.
 */
const MENU_VIEWS = REGISTERED_VIEWS;

describe("native section menus match the frontend registry", () => {
  it("lists every destination exactly once, with the same label", () => {
    const entries = [...actions.matchAll(/\("(section:[^\"]+)", "([^\"]+)"\)/g)]
      .map((match) => [match[1], match[2]]);
    const expected = REGISTERED_VIEWS.flatMap((view) =>
      (view.sections ?? []).map((section) => [`section:${view.id}:${section.id}`, section.label]),
    );
    // Written out so the registry side cannot collapse to nothing and let the
    // comparison below pass against an equally empty Rust side. Bump it when a
    // section is added or removed — the edit is the review. 11 = 3 Work
    // (Resolve and Policy folded into Overview, Remote and Settings) + 2 Code
    // (Search and Blame are toggles inside Explorer now) + 2 History (Reflog
    // and Suspects folded into Graph as lists) + 4 Insights (Secrets folded
    // into Health).
    expect(expected).toHaveLength(11);
    expect(entries.sort()).toEqual(expected.sort());
    expect(menu).toContain("actions::SECTION_MENUS");
  });

  it("exposes all Help and zoom actions in the built menu", () => {
    for (const name of ["SHORTCUTS", "DIAGNOSTICS", "DOCUMENTATION", "RELEASE_NOTES",
      "REPORT_ISSUE", "SETUP_TOOLS", "WALKTHROUGH", "PERMISSIONS", "ZOOM_IN", "ZOOM_OUT", "RESET_ZOOM"]) {
      expect(menu).toContain(`actions::${name}`);
      expect(actions).toContain(`${name} => Self::`);
    }
  });
});

describe("native menu covers every registered view", () => {
  it("has views to check", () => {
    // Guards the loop below against passing vacuously.
    expect(MENU_VIEWS.length).toBeGreaterThanOrEqual(4);
  });

  for (const view of MENU_VIEWS) {
    const constName = `TAB_${view.id.toUpperCase()}`;

    it(`${view.id} has an id constant, a parse arm and a menu item`, () => {
      // The id comes from the registry's own helper rather than being spelled
      // out again here, so the format has one owner. That helper existed to
      // make ids derivable "so a new view cannot be missed" and had no caller;
      // this is the caller.
      expect(actions, `${constName} constant missing`).toContain(
        `pub const ${constName}: &str = "${nativeTabMenuId(view.id)}"`,
      );
      expect(actions, `${constName} has no parse arm`).toContain(`${constName} => Self::`);
      // A constant with no menu item is an action nothing can emit — exactly
      // the state Reflog was in.
      expect(menu, `${constName} has no menu item`).toContain(`actions::${constName}`);
    });
  }
});

describe("every actionable native id has a frontend handler", () => {
  // The other direction of the same contract. A menu item whose id the
  // dispatcher does not recognise is inert: it appears, it can be clicked, and
  // nothing happens — with no error anywhere to notice.
  const dispatcher = readFileSync(
    new URL("../src/lib/desktop/nativeActions.ts", import.meta.url),
    "utf8",
  );

  const rustIds = [...actions.matchAll(/pub const [A-Z0-9_]+: &str = "([a-z0-9-]+)"/g)].map(
    (m) => m[1],
  );
  const handled = new Set(
    [...dispatcher.matchAll(/case "([a-z0-9-]+)":/g)].map((m) => m[1]),
  );
  const viewIds = new Set(REGISTERED_VIEWS.map((view) => nativeTabMenuId(view.id)));

  /**
   * Ids that intentionally have no handler, with the reason. `recent-empty` is
   * the disabled "No Recent Repositories" placeholder — it is created with
   * enabled=false, so it cannot be clicked.
   */
  const INERT = new Set(["recent-empty"]);

  it("found both sides to compare", () => {
    expect(rustIds.length).toBeGreaterThan(20);
    expect(handled.size).toBeGreaterThan(15);
  });

  it("leaves no clickable id without a handler", () => {
    const orphans = rustIds.filter(
      (id) => !handled.has(id) && !viewIds.has(id) && !INERT.has(id),
    );
    expect(orphans).toEqual([]);
  });

  it("keeps the inert list honest", () => {
    // An id listed as inert that gained a handler should leave the list, and
    // one that no longer exists should not linger.
    for (const id of INERT) {
      expect(rustIds, `${id} is listed inert but no longer exists`).toContain(id);
      expect(handled.has(id), `${id} is listed inert but is now handled`).toBe(false);
    }
  });
});


/**
 * No two native menu items may claim the same accelerator.
 *
 * A collision is silent: muda binds one item and the other's shortcut simply
 * never fires, which looks like a broken feature rather than a menu bug, and
 * nothing in the build says a word. `build_native_menu` itself cannot be unit
 * tested to catch it — `muda::MenuChild` can only be constructed on the main
 * thread, and a Rust test harness runs cases on worker threads, so calling it
 * panics inside the platform layer (verified, not assumed). The structure it
 * builds is still checkable from source, which is what this does.
 *
 * cfg-aware on purpose: Settings deliberately carries `CmdOrCtrl+,` twice,
 * once under `cfg(target_os = "macos")` for the App menu and once under
 * `cfg(not(target_os = "macos"))` for the File menu. Those never coexist in one
 * binary, so treating them as a collision would be a false alarm — and a
 * contract that cries wolf gets deleted, which is how the real collision
 * eventually ships.
 */
type CfgBucket = "macos" | "not-macos" | "always";

interface Accelerator {
  value: string;
  bucket: CfgBucket;
  owner: string;
  source: "custom" | "predefined";
}

/**
 * Muda's built-in accelerators for `PredefinedMenuItem` constructors
 * (`src-tauri/framework/muda/src/items/predefined.rs:L633-L693`).
 */
const PREDEFINED_ACCELERATORS: Record<string, { macos: string | null; other: string | null }> = {
  copy: { macos: "Cmd+C", other: "Ctrl+C" },
  cut: { macos: "Cmd+X", other: "Ctrl+X" },
  paste: { macos: "Cmd+V", other: "Ctrl+V" },
  paste_and_match_style: { macos: "Cmd+Alt+Shift+V", other: null },
  undo: { macos: "Cmd+Z", other: "Ctrl+Z" },
  redo: { macos: "Cmd+Shift+Z", other: "Ctrl+Y" },
  select_all: { macos: "Cmd+A", other: "Ctrl+A" },
  minimize: { macos: "Cmd+M", other: "Ctrl+M" },
  maximize: { macos: null, other: null },
  fullscreen: { macos: "Cmd+Ctrl+F", other: null },
  hide: { macos: "Cmd+H", other: "Ctrl+H" },
  hide_others: { macos: "Cmd+Alt+H", other: "Ctrl+Alt+H" },
  show_all: { macos: null, other: null },
  close_window: { macos: "Cmd+W", other: "Alt+F4" },
  quit: { macos: "Cmd+Q", other: null },
  about: { macos: null, other: null },
  services: { macos: null, other: null },
  separator: { macos: null, other: null },
};

/** Menu source with its `#[cfg(test)] mod tests` block removed. */
function menuProduction(): string {
  const marker = menu.search(/#\[cfg\(test\)\]\s*\nmod tests/);
  return marker === -1 ? menu : menu.slice(0, marker);
}

/**
 * Spans guarded by a platform cfg, as [start, end) offsets.
 *
 * An attribute guards the item, block, or slice element that follows it:
 * - when the next non-whitespace token is `&` (an array/slice element inside
 *   `&[...]`), the span ends at the top-level `,` terminating that element;
 * - when a `{` opens before the next `;`, the span ends at its matching `}`;
 * - otherwise, the span runs to the next `;`.
 */
function platformSpans(source: string): Array<{ bucket: CfgBucket; start: number; end: number }> {
  const spans: Array<{ bucket: CfgBucket; start: number; end: number }> = [];
  for (const match of source.matchAll(/#\[cfg\((not\()?target_os = "macos"\)?\)\]/g)) {
    const bucket: CfgBucket = match[1] ? "not-macos" : "macos";
    const from = match.index + match[0].length;
    let nextNonWs = from;
    while (nextNonWs < source.length && /\s/.test(source[nextNonWs])) nextNonWs += 1;
    if (source[nextNonWs] === "&") {
      let depth = 0;
      let end = source.length;
      for (let cursor = nextNonWs; cursor < source.length; cursor += 1) {
        const ch = source[cursor];
        if (ch === "(" || ch === "[" || ch === "{") depth += 1;
        else if (ch === ")" || ch === "]" || ch === "}") {
          if (depth === 0) {
            end = cursor;
            break;
          }
          depth -= 1;
        } else if (ch === "," && depth === 0) {
          end = cursor;
          break;
        }
      }
      spans.push({ bucket, start: from, end });
      continue;
    }
    const brace = source.indexOf("{", from);
    const semi = source.indexOf(";", from);
    if (brace !== -1 && (semi === -1 || brace < semi)) {
      let depth = 0;
      let end = source.length;
      for (let cursor = brace; cursor < source.length; cursor += 1) {
        if (source[cursor] === "{") depth += 1;
        else if (source[cursor] === "}") {
          depth -= 1;
          if (depth === 0) {
            end = cursor;
            break;
          }
        }
      }
      spans.push({ bucket, start: from, end });
    } else if (semi !== -1) {
      spans.push({ bucket, start: from, end: semi });
    }
  }
  return spans;
}

function resolveChord(value: string, macos: boolean): string {
  const tokens = value.split("+");
  const key = tokens.pop() ?? "";
  const modifiers = tokens
    .map((token) => {
      const lower = token.toLowerCase();
      if (lower === "cmdorctrl" || lower === "cmdorcontrol" || lower === "commandorcontrol" || lower === "commandorctrl") {
        return macos ? "cmd" : "ctrl";
      }
      if (lower === "ctrl" || lower === "control") return "ctrl";
      if (lower === "cmd" || lower === "command" || lower === "super" || lower === "meta") return "cmd";
      if (lower === "alt" || lower === "option") return "alt";
      return lower;
    })
    .sort();
  return `${modifiers.join("+")}+${key.toUpperCase()}`;
}

function ownerForSomeMatch(source: string, matchIndex: number, constName?: string): string {
  if (constName) return constName;
  const preceding = source.slice(Math.max(0, matchIndex - 200), matchIndex);
  const constDecl = /const\s+([A-Z0-9_]+)\s*:\s*Option<&str>\s*=\s*$/.exec(preceding);
  if (constDecl) return constDecl[1];
  const actionMatches = [...preceding.matchAll(/actions::([A-Z0-9_]+)/g)];
  if (actionMatches.length > 0) return actionMatches[actionMatches.length - 1][1];
  return "unknown";
}

function declaredAccelerators(): Accelerator[] {
  const source = menuProduction();
  const spans = platformSpans(source);
  const constants = new Map<string, string>();
  for (const declaration of source.matchAll(/const\s+(\w+)\s*:\s*&str\s*=\s*"([^"]+)"\s*;/g)) {
    constants.set(declaration[1], declaration[2]);
  }
  const bucketAt = (offset: number): CfgBucket => {
    const enclosing = spans.filter((span) => offset >= span.start && offset < span.end);
    return enclosing.length > 0 ? enclosing[enclosing.length - 1].bucket : "always";
  };
  const found: Accelerator[] = [];
  for (const match of source.matchAll(/Some\(\s*(?:"([^"]+)"|([A-Z][A-Z0-9_]+))\s*\)/g)) {
    // `PredefinedMenuItem::…(app, Some("Close Window"))` takes a TITLE in this
    // position, not an accelerator. Counting it would compare labels to
    // shortcuts and report nonsense.
    const preceding = source.slice(Math.max(0, match.index - 160), match.index);
    if (/PredefinedMenuItem::\w+\(\s*app\s*,\s*$/.test(preceding)) continue;
    const value = match[1] ?? constants.get(match[2] ?? "");
    if (!value) continue;
    // Accelerators always name a key with a modifier or are a function key.
    if (!/^(CmdOrCtrl|Cmd|Ctrl|Alt|Shift|F\d)/.test(value)) continue;
    found.push({
      value,
      bucket: bucketAt(match.index),
      owner: ownerForSomeMatch(source, match.index, match[2]),
      source: "custom",
    });
  }
  // Table rows — `(actions::ID, "Title", "ACCEL")` — carry the repository-tab
  // and view digits. The `Some(…)` scan above never saw them, so the view
  // digits were outside this collision check until the tables were added here.
  // A table's platform is its name: `…_MACOS` and `…_OTHER` are both compiled
  // and one is chosen by `cfg!` at runtime, so no `#[cfg]` marks them.
  for (const table of source.matchAll(/const\s+(\w+_BINDINGS\w*)\s*:[^=]*=\s*&\[([\s\S]*?)\n\];/g)) {
    const bucket: CfgBucket = table[1].endsWith("_MACOS")
      ? "macos"
      : table[1].endsWith("_OTHER")
        ? "not-macos"
        : "always";
    for (const row of table[2].matchAll(/\(\s*actions::(\w+)\s*,\s*"[^"]+"\s*,\s*"([^"]+)"\s*\)/g)) {
      found.push({ value: row[2], bucket, owner: row[1], source: "custom" });
    }
  }
  // PredefinedMenuItem constructors carry OS-level accelerators inside muda
  // (`muda/src/items/predefined.rs`). Track their effective per-platform
  // bindings so off-macOS Edit/Window predefined chords cannot silently slip
  // back into HACCEL / GtkAccelGroup.
  for (const match of source.matchAll(/PredefinedMenuItem::(\w+)\s*\(/g)) {
    const kind = match[1];
    const spec = PREDEFINED_ACCELERATORS[kind];
    if (!spec) {
      throw new Error(`unmapped PredefinedMenuItem::${kind} in menu.rs — add it to PREDEFINED_ACCELERATORS`);
    }
    const bucket = bucketAt(match.index);
    if (bucket !== "not-macos" && spec.macos) {
      found.push({
        value: spec.macos,
        bucket: "macos",
        owner: `PredefinedMenuItem::${kind}`,
        source: "predefined",
      });
    }
    if (bucket !== "macos" && spec.other) {
      found.push({
        value: spec.other,
        bucket: "not-macos",
        owner: `PredefinedMenuItem::${kind}`,
        source: "predefined",
      });
    }
  }
  return found;
}

function keyEventFromResolvedChord(chord: string) {
  const parts = chord.split("+");
  const rawKey = parts.pop() ?? "";
  const mods = new Set(parts);
  const key = rawKey === "TAB" ? "Tab" : rawKey.length === 1 ? rawKey.toLowerCase() : rawKey;
  return {
    key,
    ctrlKey: mods.has("ctrl"),
    metaKey: mods.has("cmd"),
    altKey: mods.has("alt"),
    shiftKey: mods.has("shift"),
  };
}

describe("no two native menu items claim the same accelerator", () => {
  const allAccelerators = declaredAccelerators();
  const accelerators = allAccelerators.filter((a) => a.source === "custom");

  it("finds both custom and predefined accelerators", () => {
    // A parser that silently stopped matching would make the check below pass
    // while examining nothing.
    expect(accelerators.length, "no custom accelerators parsed from menu.rs").toBeGreaterThanOrEqual(12);
    const values = accelerators.map((a) => a.value);
    expect(values, "the Open Repository accelerator went missing").toContain("CmdOrCtrl+O");
    expect(values, "a constant-declared accelerator was not resolved").toContain(
      "CmdOrCtrl+Shift+W",
    );
    const predefined = allAccelerators.filter((a) => a.source === "predefined");
    expect(predefined.length, "no PredefinedMenuItem accelerators parsed").toBeGreaterThanOrEqual(7);
    expect(predefined.some((a) => a.owner === "PredefinedMenuItem::copy" && a.bucket === "macos")).toBe(true);
    expect(predefined.some((a) => a.owner === "PredefinedMenuItem::minimize" && a.bucket === "macos")).toBe(true);
  });

  it("sees both sides of the deliberate platform split", () => {
    // Settings is the one accelerator declared twice on purpose. If cfg
    // tracking broke, both uses would land in "always" and the assertion below
    // would fail on a false alarm — or, worse, be "fixed" by weakening it.
    const settings = accelerators.filter((a) => a.value === "CmdOrCtrl+,");
    expect(settings.map((a) => a.bucket).sort()).toEqual(["macos", "not-macos"]);
  });

  it("leaves no accelerator claimed twice in one binary", () => {
    const collisions: string[] = [];
    const byValue = new Map<string, CfgBucket[]>();
    for (const { value, bucket } of accelerators) {
      byValue.set(value, [...(byValue.get(value) ?? []), bucket]);
    }
    for (const [value, buckets] of byValue) {
      if (buckets.length < 2) continue;
      // Two items collide unless every pair is on opposite platforms.
      const macos = buckets.filter((b) => b !== "not-macos").length;
      const others = buckets.filter((b) => b !== "macos").length;
      if (macos > 1 || others > 1) collisions.push(`${value} (${buckets.join(", ")})`);
    }
    expect(
      collisions,
      `these accelerators are bound by more than one menu item, so one of them ` +
        `silently never fires: ${collisions.join("; ")}`,
    ).toEqual([]);
  });

  it("sees the repository-tab and per-host view digits in the tables", () => {
    const byBucket = (bucket: CfgBucket) => accelerators.filter((a) => a.bucket === bucket).map((a) => a.value);
    for (const digit of [1, 2, 3, 4, 5, 6, 7, 8, 9]) {
      expect(byBucket("always"), `repository tab ${digit}`).toContain(`CmdOrCtrl+${digit}`);
    }
    for (const digit of [1, 2, 3]) {
      expect(byBucket("macos"), `macOS view ${digit}`).toContain(`CmdOrCtrl+Alt+${digit}`);
      expect(byBucket("not-macos"), `Windows/Linux view ${digit}`).toContain(`Ctrl+Shift+${digit}`);
    }
  });

  it("leaves no accelerator claimed twice on any host once CmdOrCtrl is resolved", () => {
    // `CmdOrCtrl+X` and `Ctrl+X` are different strings and one chord off macOS,
    // so the string comparison above cannot see that alias.
    for (const macos of [true, false]) {
      const seen = new Map<string, string>();
      for (const { value, bucket } of accelerators) {
        if (bucket === (macos ? "not-macos" : "macos")) continue;
        const chord = resolveChord(value, macos);
        expect(seen.get(chord), `${value} and ${seen.get(chord)} are one chord (macOS: ${macos})`).toBeUndefined();
        seen.set(chord, value);
      }
    }
  });

  it("keeps off-macOS native bindings disjoint from shell, terminal, AltGr, and conflicting DEFAULT_KEYS chords", () => {
    const offMacos = allAccelerators.filter((a) => a.bucket !== "macos");
    expect(offMacos.length).toBeGreaterThanOrEqual(12);

    // Native menu items that intentionally mirror the exact same global action
    // in `DEFAULT_KEYS.global`. Any OTHER overlap with `DEFAULT_KEYS.global`
    // (such as Repository Push vs `agent.next_urgent`) is a cross-action
    // collision and must fail.
    const SAME_ACTION_MIRRORS: Record<string, string> = {
      SETTINGS_ACCEL: "settings.open",
      AGENTS_ACCEL: "agents.open",
      TERMINAL_DOCK: "terminal.dock",
      ZOOM_IN: "zoom.in",
      ZOOM_OUT: "zoom.out",
      RESET_ZOOM: "zoom.reset",
    };

    const defaultKeysOffMacos = new Map<string, string>();
    for (const [chord, action] of Object.entries(DEFAULT_KEYS.global)) {
      if (!chord.includes("+")) continue;
      defaultKeysOffMacos.set(resolveChord(chord, false), action);
    }

    const violations: string[] = [];
    for (const entry of offMacos) {
      const chord = resolveChord(entry.value, false);
      if (/^ctrl\+[A-Z]$/.test(chord)) {
        violations.push(`${entry.owner} (${entry.value} -> ${chord}) binds plain Ctrl+<letter> (shell control key)`);
      }
      if (chord === "ctrl+/") {
        violations.push(`${entry.owner} (${entry.value} -> ${chord}) binds Ctrl+/ (shell undo ^_)`);
      }
      if (chord.includes("ctrl") && chord.includes("alt")) {
        violations.push(`${entry.owner} (${entry.value} -> ${chord}) uses Ctrl+Alt (AltGr)`);
      }
      const event = keyEventFromResolvedChord(chord);
      const tabChord = terminalTabChord(event);
      if (tabChord !== null) {
        violations.push(`${entry.owner} (${entry.value} -> ${chord}) collides with terminalTabChord (${tabChord})`);
      }
      const viewChord = terminalViewChord(event, "linux") ?? terminalViewChord(event, "windows");
      if (viewChord !== null) {
        violations.push(`${entry.owner} (${entry.value} -> ${chord}) collides with terminalViewChord (${viewChord})`);
      }
      const keymapAction = defaultKeysOffMacos.get(chord);
      if (keymapAction && SAME_ACTION_MIRRORS[entry.owner] !== keymapAction) {
        violations.push(
          `${entry.owner} (${entry.value} -> ${chord}) collides with DEFAULT_KEYS.global (${keymapAction})`,
        );
      }
    }

    expect(violations, violations.join("\n")).toEqual([]);
  });
});
