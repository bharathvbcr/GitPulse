import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { KEYBINDING_SPECS, parseChord } from "../src/lib/keyboard/keymap";
import { shellOwnsKey } from "../src/lib/keyboard/terminalFocus";
import { DEFAULT_KEYS, normalizeChord } from "../src/lib/stores/keymapStore";
import { terminalTabChord } from "../src/lib/terminal/tabs";
import { terminalViewChord } from "../src/lib/terminal/viewControls";
import { classifyShortcut, shouldSkipWebviewShortcut } from "../src/lib/ui/webviewShortcuts";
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
    // section is added or removed — the edit is the review. 13 = 2 Work
    // (Resolve and Policy folded into Overview; Tasks consolidated into the
    // global Tasks hub, leaving Overview and Remote) + 2 Code (Search and Blame
    // are toggles inside Explorer now) + 3 History (Reflog and Suspects folded
    // into Graph as lists; Investigate added) + 6 Insights (Secrets folded
    // into Health; Host and Search added).
    expect(expected).toHaveLength(13);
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
}

/** Menu source with its `#[cfg(test)] mod tests` block removed. */
function menuProduction(): string {
  const marker = menu.search(/#\[cfg\(test\)\]\s*\nmod tests/);
  return marker === -1 ? menu : menu.slice(0, marker);
}

/**
 * Spans guarded by a platform cfg, as [start, end) offsets.
 *
 * An attribute guards the item or block that follows it, so the span runs to
 * the end of that statement — a brace-matched block when one opens before the
 * next `;`, otherwise the statement itself.
 */
function platformSpans(source: string): Array<{ bucket: CfgBucket; start: number; end: number }> {
  const spans: Array<{ bucket: CfgBucket; start: number; end: number }> = [];
  for (const match of source.matchAll(/#\[cfg\((not\()?target_os = "macos"\)?\)\]/g)) {
    const bucket: CfgBucket = match[1] ? "not-macos" : "macos";
    const from = match.index + match[0].length;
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
    found.push({ value, bucket: bucketAt(match.index) });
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
    for (const row of table[2].matchAll(/\(\s*actions::\w+\s*,\s*"[^"]+"\s*,\s*"([^"]+)"\s*\)/g)) {
      found.push({ value: row[1], bucket });
    }
  }
  return found;
}

describe("no two native menu items claim the same accelerator", () => {
  const accelerators = declaredAccelerators();

  it("finds the accelerators at all", () => {
    // A parser that silently stopped matching would make the check below pass
    // while examining nothing.
    expect(accelerators.length, "no accelerators parsed from menu.rs").toBeGreaterThanOrEqual(12);
    const values = accelerators.map((a) => a.value);
    expect(values, "the Open Repository accelerator went missing").toContain("CmdOrCtrl+O");
    expect(values, "a constant-declared accelerator was not resolved").toContain(
      "CmdOrCtrl+Shift+W",
    );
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
    const resolve = (value: string, macos: boolean): string => {
      const tokens = value.split("+");
      const key = tokens.pop() ?? "";
      const modifiers = tokens
        .map((token) => {
          const lower = token.toLowerCase();
          if (lower === "cmdorctrl") return macos ? "cmd" : "ctrl";
          if (lower === "ctrl" || lower === "control") return "ctrl";
          if (lower === "cmd") return "cmd";
          return lower;
        })
        .sort();
      return `${modifiers.join("+")}+${key.toUpperCase()}`;
    };
    for (const macos of [true, false]) {
      const seen = new Map<string, string>();
      for (const { value, bucket } of accelerators) {
        if (bucket === (macos ? "not-macos" : "macos")) continue;
        const chord = resolve(value, macos);
        expect(seen.get(chord), `${value} and ${seen.get(chord)} are one chord (macOS: ${macos})`).toBeUndefined();
        seen.set(chord, value);
      }
    }
  });
});

interface BoundMenuItem {
  actionConst: string;
  accel: string;
  bucket: CfgBucket;
}

/**
 * Extracts `(actions::CONST, accelerator)` pairs from `menu.rs` production code
 * so cross-layer tests can verify both action identity and chord ownership.
 */
function declaredMenuBindings(): BoundMenuItem[] {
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

  const bindings: BoundMenuItem[] = [];
  for (const match of source.matchAll(
    /item\(\s*app\s*,\s*actions::([A-Z0-9_]+)\s*,\s*"[^"]*"\s*,\s*Some\(\s*(?:"([^"]+)"|([A-Z][A-Z0-9_]+))\s*\)\s*\)/g,
  )) {
    const accel = match[2] ?? constants.get(match[3] ?? "");
    if (!accel) continue;
    bindings.push({
      actionConst: match[1],
      accel,
      bucket: bucketAt(match.index),
    });
  }
  // Work view uses `default_accelerator(actions::TAB_WORK)` -> WORK_ACCEL.
  const workAccel = constants.get("WORK_ACCEL");
  if (workAccel) {
    bindings.push({ actionConst: "TAB_WORK", accel: workAccel, bucket: "always" });
  }
  for (const table of source.matchAll(/const\s+(\w+_BINDINGS\w*)\s*:[^=]*=\s*&\[([\s\S]*?)\n\];/g)) {
    const bucket: CfgBucket = table[1].endsWith("_MACOS")
      ? "macos"
      : table[1].endsWith("_OTHER")
        ? "not-macos"
        : "always";
    for (const row of table[2].matchAll(/\(\s*actions::([A-Z0-9_]+)\s*,\s*"[^"]+"\s*,\s*"([^"]+)"\s*\)/g)) {
      bindings.push({ actionConst: row[1], accel: row[2], bucket });
    }
  }
  return bindings;
}

describe("off-macOS native menu accelerators are display-only and conflict-free across layers", () => {
  const mudaGtk = readFileSync(
    new URL("../src-tauri/framework/muda/src/platform_impl/gtk/mod.rs", import.meta.url),
    "utf8",
  );
  const mudaWin = readFileSync(
    new URL("../src-tauri/framework/muda/src/platform_impl/windows/mod.rs", import.meta.url),
    "utf8",
  );

  it("keeps GTK menu accelerators display-only via AccelLabel without AccelGroup registration", () => {
    expect(mudaGtk).not.toContain(".add_accelerator(");
    expect(mudaGtk).not.toContain(".add_accel_group(");
    expect(mudaGtk).toContain("accel_label.set_accel(");
  });

  it("keeps Windows menu accelerators display-only in menu text without HACCEL registration", () => {
    // Menu text still renders `\t{accelerator}` hints for visual labels.
    expect(mudaWin).toContain('format!("{}\\t{accelerator}", args.text)');
    expect(mudaWin).toContain('format!("{text}\\t{accelerator}")');

    // Neither attach_item nor set_accelerator registers live HACCEL entries.
    const attachStart = mudaWin.indexOf("fn attach_item(");
    const attachEnd = mudaWin.indexOf("unsafe fn insert_into(", attachStart);
    expect(attachStart).toBeGreaterThan(-1);
    expect(attachEnd).toBeGreaterThan(attachStart);
    const attachBody = mudaWin.slice(attachStart, attachEnd);
    expect(attachBody).not.toContain("register_accelerator_tables_for_subtree(");
    expect(attachBody).toContain("child.accel = None;");

    const setAccelStart = mudaWin.indexOf("pub fn set_accelerator(");
    const setAccelEnd = mudaWin.indexOf("fn redraw_menu_bars(", setAccelStart);
    expect(setAccelStart).toBeGreaterThan(-1);
    expect(setAccelEnd).toBeGreaterThan(setAccelStart);
    const setAccelBody = mudaWin.slice(setAccelStart, setAccelEnd);
    expect(setAccelBody).not.toContain("table.insert(");
    expect(setAccelBody).toContain("self.accel = None;");
  });

  it("has no cross-layer action collision between menu.rs and DEFAULT_KEYS.global", () => {
    // Map menu.rs action constants to their canonical keymapStore action ids.
    const MENU_TO_KEYMAP_ACTION: Readonly<Record<string, string>> = {
      OPEN: "repo.open",
      CLONE: "repo.clone",
      CLOSE_TAB: "repo.close_tab",
      REOPEN_REPO_TAB: "repo.reopen_tab",
      SETTINGS: "settings.open",
      FLEET: "fleet.open",
      AGENTS: "agents.open",
      TERMINAL_DOCK: "terminal.dock",
      REFRESH: "repo.refresh",
      TOGGLE_THEME: "theme.toggle",
      ZOOM_IN: "zoom.in",
      ZOOM_OUT: "zoom.out",
      RESET_ZOOM: "zoom.reset",
      FETCH: "repo.fetch",
      PULL: "repo.pull",
      PUSH: "repo.push",
      SHORTCUTS: "shortcuts.open",
      // The view tabs: the native menu and the in-app keymap bind the same
      // chord to each, and both mean the same destination.
      TAB_WORK: "view.work",
      TAB_CODE: "view.code",
      TAB_HISTORY: "view.history",
      TAB_INSIGHTS: "view.insights",
      TAB_MAVI: "view.mavi",
    };

    const bindings = declaredMenuBindings();
    expect(bindings.length).toBeGreaterThanOrEqual(20);

    for (const mac of [true, false]) {
      const keymapByChord = new Map<string, string>();
      for (const [rawChord, action] of Object.entries(DEFAULT_KEYS.global)) {
        const norm = normalizeChord(rawChord, mac);
        expect(norm, `unparseable DEFAULT_KEYS chord ${rawChord}`).not.toBeNull();
        keymapByChord.set(norm!, action);
      }

      for (const entry of bindings) {
        if (entry.bucket === (mac ? "not-macos" : "macos")) continue;
        const norm = normalizeChord(entry.accel, mac);
        expect(norm, `unparseable menu.rs chord ${entry.accel}`).not.toBeNull();
        const keymapAction = keymapByChord.get(norm!);
        if (!keymapAction) continue;
        const expectedAction = MENU_TO_KEYMAP_ACTION[entry.actionConst];
        expect(
          keymapAction,
          `chord ${entry.accel} (${norm}, mac=${mac}) collides: menu.rs binds ${entry.actionConst} while DEFAULT_KEYS binds ${keymapAction}`,
        ).toBe(expectedAction);
      }
    }

    // Explicitly verify Repository Push and agent.next_urgent no longer collide.
    const pushEntry = bindings.find((b) => b.actionConst === "PUSH");
    expect(pushEntry, "PUSH menu item not found in menu.rs").toBeDefined();
    const urgentChord = Object.entries(DEFAULT_KEYS.global).find(
      ([, action]) => action === "agent.next_urgent",
    )?.[0];
    expect(urgentChord).toBe("CmdOrCtrl+Shift+U");
    for (const mac of [true, false]) {
      expect(normalizeChord(pushEntry!.accel, mac)).not.toBe(normalizeChord(urgentChord!, mac));
    }
  });

  it("ensures every off-macOS menu accelerator has a matching webview binding", () => {
    const bindings = declaredMenuBindings().filter((b) => b.bucket !== "macos");
    const defaultGlobalChords = new Set(
      Object.keys(DEFAULT_KEYS.global)
        .map((c) => normalizeChord(c, false))
        .filter((c): c is string => c !== null),
    );
    const appKeymapChords = new Set(
      KEYBINDING_SPECS.map((spec) => {
        const parsed = parseChord(spec.defaultOther, "linux");
        if (!parsed) return null;
        const parts: string[] = [];
        if (parsed.alt) parts.push("alt");
        if (parsed.meta) parts.push("cmd");
        if (parsed.ctrl) parts.push("ctrl");
        if (parsed.shift) parts.push("shift");
        const key = parsed.key === "+" ? "=" : parsed.key;
        return parts.length > 0 ? `${parts.join("+")}+${key}` : key;
      }).filter((c): c is string => c !== null),
    );

    const repoTabWebviewChord = (norm: string): boolean => {
      if (norm === "ctrl+tab" || norm === "ctrl+shift+tab") {
        return (
          classifyShortcut(
            {
              key: "Tab",
              code: "Tab",
              ctrlKey: true,
              altKey: false,
              metaKey: false,
              shiftKey: norm.includes("shift"),
            },
            false,
          ) === "cycleTabs"
        );
      }
      const digit = norm.match(/^ctrl\+([1-9])$/);
      if (digit) {
        return (
          classifyShortcut(
            {
              key: digit[1],
              code: `Digit${digit[1]}`,
              ctrlKey: true,
              altKey: false,
              metaKey: false,
              shiftKey: false,
            },
            false,
          ) === "jumpToTab"
        );
      }
      return false;
    };

    const missing: string[] = [];
    for (const entry of bindings) {
      const norm = normalizeChord(entry.accel, false);
      expect(norm, `unparseable off-macOS chord ${entry.accel}`).not.toBeNull();
      const covered =
        defaultGlobalChords.has(norm!) ||
        appKeymapChords.has(norm!) ||
        repoTabWebviewChord(norm!);
      if (!covered) missing.push(`${entry.actionConst} (${entry.accel})`);
    }
    expect(missing, `off-macOS menu accelerators without webview handlers: ${missing.join(", ")}`).toEqual([]);
  });

  it("keeps PredefinedMenuItem Edit/Window chords and shell Control chords owned by the shell in a focused terminal", () => {
    const terminalTarget = {
      closest: (selector: string) => (selector === "[data-terminal-session] .xterm" ? {} : null),
    };
    // Edit predefined items (Ctrl+C/X/V/A/Z/Y), Window Minimize (Ctrl+M), and
    // common shell/app chords (Ctrl+R/F/O//) must all be owned by the shell
    // when focus is inside a terminal.
    for (const key of ["c", "x", "v", "a", "z", "y", "m", "r", "f", "o", "/"]) {
      expect(
        shellOwnsKey({ target: terminalTarget, ctrlKey: true, metaKey: false }),
        `Ctrl+${key.toUpperCase()} should be owned by shell in terminal`,
      ).toBe(true);
    }
    // Terminal tab chords and terminal find must resolve in terminal handlers off macOS.
    expect(terminalTabChord({ key: "Tab", ctrlKey: true, metaKey: false, altKey: false, shiftKey: false })).toBe("next");
    expect(terminalTabChord({ key: "Tab", ctrlKey: true, metaKey: false, altKey: false, shiftKey: true })).toBe("prev");
    expect(terminalTabChord({ key: "T", ctrlKey: true, metaKey: false, altKey: false, shiftKey: true })).toBe("new");
    expect(terminalTabChord({ key: "W", ctrlKey: true, metaKey: false, altKey: false, shiftKey: true })).toBe("close");
    expect(
      terminalViewChord({ key: "F", ctrlKey: true, metaKey: false, altKey: false, shiftKey: true }, "linux"),
    ).toBe("find");
    expect(
      terminalViewChord({ key: "F", ctrlKey: true, metaKey: false, altKey: false, shiftKey: true }, "windows"),
    ).toBe("find");

    // Webview shortcut guard must stand down on macOS under Tauri, and NEVER
    // stand down off macOS since off-macOS menus are display-only.
    expect(
      shouldSkipWebviewShortcut(
        { key: "w", code: "KeyW", ctrlKey: true, altKey: false, metaKey: false, shiftKey: true },
        true,
        false,
      ),
    ).toBe(false);
    expect(
      shouldSkipWebviewShortcut(
        { key: "w", code: "KeyW", ctrlKey: false, altKey: false, metaKey: true, shiftKey: true },
        true,
        true,
      ),
    ).toBe(true);
  });
});
