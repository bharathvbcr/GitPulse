// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import SettingsModal from "./SettingsModal.svelte";
import { SETTINGS_SECTIONS } from "../ui/settingsSections";
import { SETTINGS_CATALOG, matchSettings } from "../ui/settingsCatalog";
import { SETTINGS_GROUPS } from "../ui/settingsGroups";
import { ACCENTS } from "../ui/accents";
import { TAB_WIDTHS } from "../ui/codeDisplay";
import { VIEW_TABS } from "../repos/persist";
import { viewNavItemFor } from "../views/viewNav";
import { interfaceStore } from "../stores/interfaceStore";
import { resetHostPlatformForTests } from "../stores/platformStore";
import { MANVI_FOCUS_LIST } from "../ui/manviFocus";
import { updaterChannelStatus, type InstallKind } from "../updates/updaterClient";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "SettingsModal.svelte"),
  "utf8",
);

// Appearance and Permissions rows moved out of the modal into their own components;
// all three files stamp `data-setting` ids.
const appearanceSource = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "AppearanceSettings.svelte"),
  "utf8",
);
const permissionsSource = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "PermissionsSettings.svelte"),
  "utf8",
);

const awakeSource = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "AwakeSettings.svelte"),
  "utf8",
);

const appCss = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "..", "..", "app.css"),
  "utf8",
);

const open = () => render(SettingsModal, { props: { isOpen: true } }).body;

/**
 * Markup comments removed, repeated until nothing changes: one pass over
 * `<!<!---->--` leaves a fresh `<!--` behind.
 */
function withoutComments(markup: string): string {
  for (let previous = ""; previous !== markup; ) {
    previous = markup;
    markup = markup.replace(/<!--[\s\S]*?-->/g, "");
  }
  return markup;
}

it("shows the saved branch cap as chosen, and saves a choice as a number", () => {
  const chosen = () => {
    const group = open().split('aria-label="Branch and remote cap"')[1]!.split("</div>")[0]!;
    return [...group.matchAll(/aria-pressed="true"[^>]*title="([^"]*)"/g)].map((match) => match[1]);
  };
  try {
    interfaceStore.setGraphRefCap(32);
    expect(chosen()).toEqual([expect.stringContaining("up to 32")]);
    interfaceStore.setGraphRefCap("unlimited");
    expect(chosen()).toEqual([expect.stringContaining("no cap")]);
  } finally {
    interfaceStore.setGraphRefCap("auto");
  }
  // Clicks don't run in a server render, so the handler is read.
  expect(source).toMatch(/const cap = parseGraphRefCap\(choice\);\s*if \(cap !== null\) interfaceStore\.setGraphRefCap\(cap\);/);
});

it("strips a comment whose removal exposes another opener", () => {
  expect(withoutComments('<!<!---->-- <div data-setting="x"> -->')).toBe("");
});

/**
 * Every `data-setting` div opened while another one is still open, as
 * "inner in outer". Walks div open and close tags in order, comments
 * stripped; a tag cut short by an arrow inside an attribute still counts as
 * one open div, which is all the walk needs.
 */
function nestedSettings(markup: string): string[] {
  const found: string[] = [];
  const open: (string | null)[] = [];
  for (const tag of withoutComments(markup).matchAll(/<div\b[^>]*>|<\/div>/g)) {
    if (tag[0] === "</div>") { open.pop(); continue; }
    const id = /data-setting="([^"]+)"/.exec(tag[0])?.[1] ?? null;
    const outer = open.filter((entry): entry is string => entry !== null).at(-1);
    if (id && outer) found.push(`${id} in ${outer}`);
    open.push(id);
  }
  return found;
}

/**
 * A label as it appears in rendered markup.
 *
 * Svelte escapes text, so a label carrying `&`, `<` or `>` never appears
 * literally in the body — "Diff & code" renders as "Diff &amp; code". Comparing
 * the raw catalog string against HTML would fail on the label rather than on
 * the missing panel it is supposed to be checking for.
 */
function asRendered(text: string): string {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");
}

/**
 * Panel markup with runs of whitespace collapsed.
 *
 * Template copy is wrapped for the 100-column source, so a sentence renders
 * with newlines and indentation inside it. An assertion on a phrase that
 * happens to straddle a wrap would fail on the formatting rather than on the
 * missing copy it is checking for.
 */
function prose(chunk: string): string {
  return chunk.replace(/\s+/g, " ");
}

/** The markup of one category panel, so an assertion cannot pass on a neighbour. */
function panel(body: string, id: string): string {
  const start = body.indexOf(`id="settings-panel-${id}"`);
  expect(start, `no panel for ${id}`).toBeGreaterThan(-1);
  const next = SETTINGS_SECTIONS.map((entry) => body.indexOf(`id="settings-panel-${entry.id}"`))
    .filter((index) => index > start)
    .sort((a, b) => a - b)[0];
  return body.slice(start, next ?? body.length);
}

describe("SettingsModal", () => {
  it("renders nothing while closed", () => {
    const { body } = render(SettingsModal, { props: { isOpen: false } });
    expect(body).not.toContain('role="dialog"');
  });

  it("exposes theme and density as labelled stateful controls", () => {
    const body = open();

    expect(body).toContain('role="dialog"');
    expect(body).toContain('aria-label="Theme appearance"');
    expect(body).toContain('aria-label="Density"');
    expect(body).toContain('aria-label="Graph width"');
    // Every option is a pressed/unpressed toggle.
    expect(body).toContain('aria-pressed="true"');
    expect(body).toContain('aria-pressed="false"');
    // Theme options: system is the default preference in a fresh store.
    expect(body).toContain("System");
    expect(body).toContain("Light");
    expect(body).toContain("Dark");
    // Density options (sole owner since the commit filter bar dropped its control).
    expect(body).toContain("Spacious");
    expect(body).toContain("Comfortable");
    expect(body).toContain("Compact");
    expect(body).toContain("Balanced");
    expect(body).toContain("Wide");
    expect(body).toContain("Full");
  });

  it("owns the interface visibility switches", () => {
    const body = open();

    expect(body).toContain('role="switch"');
    expect(body).toContain('aria-label="Show the language mix in the status bar"');
    expect(body).toContain('aria-label="Show Manvi status"');
    // Defaults are on, so both switches render checked.
    expect(body).toContain('aria-checked="true"');
  });

  it("keeps every setting and the Done action reachable at the 900 by 600 minimum window", () => {
    // The rail and the panel scroll independently: a long panel must not be
    // able to push the categories or the footer buttons off a short window.
    expect(source).toContain("max-h-[calc(100vh-2rem)]");
    expect(source).toContain("min-h-0 flex-1 overflow-y-auto");
    expect(source).toContain("w-52 shrink-0 overflow-y-auto");
    expect(source).toContain("shrink-0");
  });
});

describe("SettingsModal category rail", () => {
  const body = open();

  it.each(SETTINGS_SECTIONS.map((entry) => [entry.id, entry.label] as const))(
    "gives %s a rail tab and a panel it controls",
    (id, label) => {
      // Derived from the catalog, so adding a category without its panel
      // fails here instead of rendering an empty pane.
      expect(body).toContain(`id="settings-tab-${id}"`);
      expect(body).toContain(`aria-controls="settings-panel-${id}"`);
      expect(body).toContain(`id="settings-panel-${id}"`);
      expect(body).toContain(`aria-labelledby="settings-tab-${id}"`);
      expect(body).toContain(asRendered(label));
    },
  );

  it("shows exactly one panel at a time", () => {
    const visible = SETTINGS_SECTIONS.filter((entry) => {
      const chunk = panel(body, entry.id);
      const tag = chunk.slice(0, chunk.indexOf(">"));
      return !/\shidden(\s|=|$)/.test(tag);
    });
    expect(visible.map((entry) => entry.id)).toEqual(["appearance"]);
  });

  it("names the dialog through its heading rather than a duplicate label", () => {
    expect(body).toContain('aria-labelledby="settings-modal-title"');
    expect(body).toContain('id="settings-modal-title"');
  });
});

describe("SettingsModal layout options", () => {
  const body = open();

  it("offers the chrome the main window can drop", () => {
    const layout = panel(body, "layout");
    expect(layout).toContain('aria-label="Status bar detail"');
    expect(layout).toContain('aria-label="Diagnostics button visibility"');
    // Header button labels: Automatic follows the header's width, Icons only
    // overrides it. Restored after the header rebuild dropped the choice.
    expect(layout).toContain('data-setting="header-labels"');
    expect(layout).toContain('aria-label="Header button labels"');
    expect(layout).toContain(">Automatic");
    expect(layout).toContain(">Icons only");
    expect(layout).toContain(
      'aria-label="Hide the repository tab strip while a single repository is open"',
    );
    expect(layout).toContain('aria-label="Show the language mix in the status bar"');
    expect(layout).toContain('aria-label="Show Manvi status"');
    expect(prose(layout)).toContain("Policy and local-model status: in the status bar on a repository, in the title bar on Fleet, Agents and Tasks.");
  });

  it("says a hidden status bar still comes back for anything that needs attention", () => {
    // The setting would otherwise read as "never show me this again", which
    // is not what it does — and must not be what a user believes it does.
    const layout = panel(body, "layout");
    expect(layout).toContain("parked merge or rebase");
    expect(layout).toContain("unresolved");
    expect(layout).toContain("watcher");
  });

  it("offers every status-bar and diagnostics choice, with the defaults selected", () => {
    const layout = panel(body, "layout");
    for (const label of ["Full", "Compact", "Hidden", "Always", "When recorded", "Automatic", "Icons only"]) {
      expect(layout, `missing option ${label}`).toContain(`>${label}`);
    }
    // *Which* options are pressed, not how many. A bare count agreed just as
    // readily when the wrong ones were selected — "Compact" and "When
    // recorded" would have satisfied `toHaveLength(2)` — and then broke, with
    // nothing in the failure naming the cause, the first time this panel grew
    // another segment. Reading the label out of each pressed button checks the
    // thing the test is named for and survives a fourth one being added.
    const pressed = [...layout.matchAll(/aria-pressed="true"[^>]*>\s*([^<]*?)\s*</g)].map(
      (match) => match[1],
    );
    expect(pressed.sort()).toEqual(["Always", "Automatic", "Full", "Left", "Only code files"]);
  });
});

describe("SettingsModal view visibility", () => {
  const body = open();

  it("offers a checkbox for every registered view", () => {
    const views = panel(body, "views");
    for (const tab of VIEW_TABS) {
      const label = viewNavItemFor(tab)?.label;
      expect(label, `no nav item for ${tab}`).toBeTruthy();
      expect(views, `no checkbox for ${tab}`).toContain(
        `aria-label="Show ${label} in the header"`,
      );
    }
    // Nothing is hidden by default, so every box renders checked.
    expect(views).not.toContain('type="checkbox" checked={false}');
  });

  it("states that hiding a view is cosmetic, not a loss of access", () => {
    const views = panel(body, "views");
    expect(views).toContain("command palette");
    expect(views).toContain("View menu");
    expect(views).toContain("Work reappears");
  });
});

describe("SettingsModal automatic GitHub alerts", () => {
  it("checks GitHub alerts on launch by default and names the gh CLI cost", () => {
    const analysis = panel(open(), "analysis");
    expect(analysis).toContain(
      'aria-label="Automatically check GitHub Dependabot and code scanning alerts when a repository opens"',
    );
    expect(analysis).toContain("On by default");
    expect(analysis).toContain("GitHub CLI");
    expect(analysis).toContain("Critical and high");
  });
});

describe("SettingsModal bell toggle", () => {
  it("offers counting a terminal bell as waiting, off by default, and says what on and off mean", () => {
    const agents = panel(open(), "agents");
    const start = agents.indexOf('data-setting="bell-asks"');
    expect(start, "no bell-asks row in the agents panel").toBeGreaterThan(-1);
    const row = prose(agents.slice(start, start + 2500));
    expect(row).toContain("Count a terminal bell as waiting for you");
    expect(row).toMatch(/role="switch"[^>]*aria-checked="false"|aria-checked="false"[^>]*role="switch"/);
    expect(row).toContain("Off by default");
    expect(row).toContain("menu-bar count");
    // Turning it on counts a bell across the board, task pane, Agents view and tray.
    expect(row).toContain("the Agents view and the menu-bar count");
    expect(row).toContain("While off, the Agents view also stops listing a bell as a reason");
    expect(row).toContain("reports through its hooks");
  });
});

describe("SettingsModal automatic coverage toggle", () => {
  it("offers automatic coverage generation as an explicit opt-in, off by default", () => {
    const body = open();
    expect(body).toContain(
      'aria-label="Automatically generate coverage for repositories that have none"',
    );
    // Rendered from the stored preference, which defaults to off.
    expect(body).toContain('aria-checked="false"');
  });

  it("states the cost before the user turns it on", () => {
    // Running a repository's test suites and writing artifacts into its
    // working tree is not what a settings toggle is normally assumed to do.
    // Scoped to the Analysis panel: the Updates panel also opens "Off by
    // default", and an unscoped assertion passed with this copy deleted.
    const analysis = panel(open(), "analysis");
    expect(analysis).not.toBe("");
    expect(analysis).toContain("Off by default");
    expect(analysis).toContain("writes coverage artifacts into the working tree");
    expect(analysis).toContain("never reported as a clean result");
  });
});

describe("SettingsModal MCP / Agent Plugins", () => {
  it("names the plugin package, the protocol version and the read-only guarantee", () => {
    // Pinned on what the panel promises rather than the package's marketing
    // name: the manifest filenames and protocol come from the Rust side and
    // have been renamed before, but "read-only" is a claim about behaviour
    // and must never quietly disappear from the copy.
    const agents = panel(open(), "agents");
    expect(agents).toContain("plugin.json");
    expect(agents).toContain("mcp.json");
    expect(agents).toContain("MCP 2026-07-28");
    expect(agents).toContain("read-only");
  });

  it("loads installer facts through cmd_mcp_info rather than guessing a path", () => {
    expect(source).toContain("getMcpInfo");
    expect(source).toContain("plugin.json");
    expect(source).toContain("mcp.json");
    expect(source).toContain("waylode_insights");
  });

  it("copies the resolved absolute-path manifests and reports an unreachable hook binary", () => {
    // The shipped manifests name bare `gitpulse-mcp` / `gitpulse-hook`, which a
    // released app never puts on PATH; what Settings copies is built from the
    // path it resolved, and nothing is offered when the hook binary is missing.
    expect(source).toContain('copyMcp("mcp", mcpInfo?.mcp_config_json ?? "")');
    expect(source).toContain('copyMcp("hooks", mcpInfo?.hooks_config_json ?? "")');
    expect(source).toContain("disabled={!mcpInfo.hooks_config_json}");
    // Windows deciding hooks block a missing binary through `onFailure`, which
    // Claude Code honours from 2.1.295; the floor is stated beside the copy.
    expect(source).toContain('data-testid="hooks-version-floor"');
    expect(source).toContain("Claude Code 2.1.295 or later");
    expect(source).not.toContain("plugin_mcp_json");
    expect(source).toContain("not reachable.");
    expect(source).toContain("hook_on_path");
  });
});

describe("SettingsModal restore defaults", () => {
  it("confirms first, then resets every store this page writes to", () => {
    expect(open()).toContain("Restore defaults");
    const fn = source.slice(
      source.indexOf("async function restoreDefaults"),
      source.indexOf("const SECTION_ICONS"),
    );
    expect(fn).toContain("askConfirm");
    expect(fn).toContain("if (!confirmed) return;");
    // Both owners, or "defaults" would silently mean "some of them". Density
    // is a field of the interface preferences now, so `restoreUserDefaults()` restores it while keeping saved user libraries.
    expect(fn).toContain("interfaceStore.restoreUserDefaults()");
    expect(fn).not.toContain("densityStore");
    expect(fn).toContain("setTheme(");
  });
});


describe("SettingsModal is wired to the search catalog", () => {
  /** Every `data-setting` id the template stamps on a control row. */
  const stamped = [...(source + appearanceSource + permissionsSource + awakeSource).matchAll(/data-setting="([^"]+)"/g)].map((m) => m[1]);

  it("stamps each id exactly once, so a filter cannot half-hide a row", () => {
    expect(new Set(stamped).size).toBe(stamped.length);
  });

  it("never nests one entry's row inside another's, so a match cannot be hidden by its parent", () => {
    // A row inside another row's wrapper is hidden whenever the search
    // matches it but not the wrapper — the reader gets the right panel with
    // nothing in it. That is what happened to the agent rows inside
    // external-tools.
    expect(nestedSettings(source)).toEqual([]);
    expect(nestedSettings(appearanceSource)).toEqual([]);
    expect(nestedSettings(permissionsSource)).toEqual([]);
    expect(nestedSettings(awakeSource)).toEqual([]);
    expect(nestedSettings('<div data-setting="a"><div data-setting="b"></div></div>')).toEqual(["b in a"]);
    expect(nestedSettings('<div data-setting="a"></div><div data-setting="b"><div></div></div>')).toEqual([]);
  });

  it("has a catalog entry for every control on the page", () => {
    // Without one the control is unfindable by search — present, but only to
    // someone who already knew which category to open.
    const known = new Set(SETTINGS_CATALOG.map((entry) => entry.id));
    for (const id of stamped) {
      expect(known, `no catalog entry for data-setting="${id}"`).toContain(id);
    }
  });

  it("has a control on the page for every catalog entry", () => {
    // The other direction: an entry with no control is a search result that
    // opens a panel and highlights nothing.
    for (const entry of SETTINGS_CATALOG) {
      expect(stamped, `catalog entry ${entry.id} has no control`).toContain(entry.id);
    }
  });

  it("puts each control in the panel its catalog entry names", () => {
    const body = open();
    for (const entry of SETTINGS_CATALOG) {
      expect(
        panel(body, entry.section),
        `${entry.id} is not inside the ${entry.section} panel`,
      ).toContain(`data-setting="${entry.id}"`);
    }
  });

  it("hides each row the filter drops, unless the whole category goes with it", () => {
    // A control that ignores the filter would sit in a panel of hits looking
    // like one of them. The exception is a category with a single control:
    // filtering removes the category from the rail outright, so there is no
    // panel left to render a stale row into.
    const soleControl = new Set(
      SETTINGS_CATALOG.filter(
        (entry) =>
          SETTINGS_CATALOG.filter((other) => other.section === entry.section).length === 1,
      ).map((entry) => entry.id),
    );
    for (const id of stamped) {
      if (soleControl.has(id)) continue;
      expect(
        prose(source + appearanceSource + permissionsSource + awakeSource),
        `data-setting="${id}" is not gated on the filter`,
      ).toContain(`data-setting="${id}" hidden={!shown("${id}")}`);
    }
  });

  it("makes the hidden attribute actually hide, whatever utilities a row carries", () => {
    // The UA sheet's `[hidden] { display: none }` loses to any author rule
    // that sets `display`, so a row with `flex` on it stayed on screen while
    // marked hidden. The action rows here carry `flex`; the filter is only as
    // honest as this rule, so assert the rule rather than counting the rows.
    const flexRows = [...source.matchAll(/<div\b([^>]*data-setting="([^"]+)"[^>]*)>/g)]
      .filter(([, attrs]) => /class="[^"]*\bflex\b/.test(attrs));
    expect(flexRows.length).toBeGreaterThan(0);
    expect(appCss.replace(/\s+/g, " ")).toContain("[hidden] { display: none !important; }");
  });

  it("offers a labelled search box that can be cleared", () => {
    const body = open();
    expect(body).toContain('aria-label="Search settings"');
    // The clear button only exists while there is something to clear.
    expect(body).not.toContain('aria-label="Clear settings search"');
    expect(source).toContain('aria-label="Clear settings search"');
  });
});

describe("SettingsModal category rail keyboard support", () => {
  const body = open();

  it("is a single tab stop with the selected category focusable", () => {
    // `role="tab"` promises arrow-key movement. Before the roving tabindex
    // the rail was a tablist in name only: eight separate tab stops, none of
    // which answered an arrow key.
    expect(body.match(/tabindex="0"/g) ?? []).toHaveLength(1);
    const settingsManviAnchors = MANVI_FOCUS_LIST.filter(
      (target) => target.destination.kind === "settings",
    ).length;
    expect(body.match(/tabindex="-1"/g) ?? []).toHaveLength(
      // Every unselected tab, the dialog container itself, and the Settings Manvi
      // card anchors (programmatic focus targets for deep links, not tab stops).
      SETTINGS_SECTIONS.length - 1 + 1 + settingsManviAnchors,
    );
  });

  it("moves selection with the arrow keys, wrapping, plus Home and End", () => {
    const fn = source.slice(
      source.indexOf("function onRailKeydown"),
      source.indexOf("/** Result of the most recent manual check"),
    );
    for (const key of ["ArrowDown", "ArrowUp", "Home", "End"]) {
      expect(fn, `no handling for ${key}`).toContain(key);
    }
    expect(fn).toContain("preventDefault");
    // Selection follows focus, so the focus has to travel with it.
    expect(fn).toContain(".focus()");
  });
});

describe("SettingsModal theme segment", () => {
  it("re-reads the preference on open rather than trusting a mount snapshot", () => {
    // ⌘-shortcuts and the native View menu set the theme from outside this
    // modal. A segment left on its mount-time snapshot reads as selected
    // while something else is in force, which is the same failure as a
    // setting that does nothing.
    expect(source).toContain("if (isOpen) themePreference = themeStore.preference();");
  });
});

describe("SettingsModal appearance additions", () => {
  const body = open();
  const appearance = panel(body, "appearance");

  it("offers every accent as a checkable radio, with the default selected", () => {
    for (const accent of ACCENTS) {
      expect(appearance, `no swatch for ${accent.id}`).toContain(
        `aria-label="${accent.label} accent"`,
      );
    }
    // Same shape as every other single-choice control here: a labelled group
    // of aria-pressed buttons, exactly one of them pressed.
    expect(appearance).toContain('role="group" aria-label="Accent color"');
    const swatches = appearance.slice(
      appearance.indexOf('aria-label="Accent color"'),
      appearance.indexOf('data-setting="ui-scale"'),
    );
    expect(swatches.match(/aria-pressed="true"/g) ?? []).toHaveLength(1);
    expect(swatches).toContain('aria-pressed="true" aria-label="Blue accent"');
  });

  it("says an accent stays legible in both themes rather than leaving it implied", () => {
    expect(prose(appearance)).toContain("light and dark");
    expect(prose(appearance)).toContain("WCAG AA");
  });

  it("offers reduce motion as an opt-in that cannot overrule the system", () => {
    expect(appearance).toContain('aria-label="Reduce interface motion"');
    // The copy has to say which direction the setting works in: "off" means
    // follow the system, not "animate anyway".
    expect(prose(appearance)).toContain("follows the system setting");
    expect(prose(appearance)).toContain("It can only add reduction");
  });

  it("offers both timestamp styles with a preview of the one in force", () => {
    expect(appearance).toContain('aria-label="Timestamp style"');
    expect(appearance).toContain(">Relative");
    expect(appearance).toContain(">Date");
    // A fresh store is relative, and the preview is pinned to a fixed instant
    // three days back so it reads the same on every render.
    expect(appearance).toContain("3d ago");
  });
});

describe("SettingsModal diff and code panel", () => {
  const body = open();
  const diff = panel(body, "diff");

  it("says these are defaults, not a lock on the toolbar", () => {
    // Otherwise the panel reads as "force every diff unified", which would be
    // a different and much worse setting.
    expect(prose(diff)).toContain("opens");
    expect(prose(diff)).toContain("toolbar");
  });

  it("offers the default layout, with unified selected", () => {
    expect(diff).toContain('aria-label="Default diff layout"');
    expect(diff).toContain(">Unified");
    expect(diff).toContain(">Split");
  });

  it("offers wrap, syntax and whitespace defaults in their shipped states", () => {
    expect(diff).toContain('aria-label="Open diffs with word wrap on"');
    expect(diff).toContain('aria-label="Open diffs with syntax highlighting on"');
    expect(diff).toContain(
      'aria-label="Open repositories with whitespace-only changes ignored"',
    );
    expect(diff).toContain('aria-label="Color code in Markdown"');
    expect(diff).toContain('aria-label="Typeset math in Markdown"');
    // Wrap off, syntax on, whitespace off, both Markdown ones off — one switch checked of the five.
    const switches = diff.match(/role="switch"[^>]*aria-checked="(true|false)"/g) ?? [];
    expect(switches).toHaveLength(5);
    expect(switches.filter((s) => s.includes('"true"'))).toHaveLength(1);
  });

  it("names the wrap ceiling instead of letting the switch look unconditional", () => {
    // Wrapping is refused above WRAP_MAX_LINES in DiffViewer; a default that
    // silently does not apply is exactly the kind of quiet failure to avoid.
    expect(prose(diff)).toContain("4,000 rows");
  });

  it("says ignoring whitespace hides it from reading, never from the commit", () => {
    expect(prose(diff)).toContain("real bytes");
  });

  it("offers every tab width, with the CSS initial value selected", () => {
    expect(diff).toContain('aria-label="Tab width"');
    for (const width of TAB_WIDTHS) {
      expect(diff, `missing tab width ${width}`).toContain(`>${width}`);
    }
    expect(prose(diff)).toContain("Display only");
  });
});

describe("SettingsModal Manvi cards in Agents", () => {
  it("renders the Manvi cards under their catalog headings inside the agents panel", () => {
    const agents = panel(open(), "agents");
    for (const heading of [
      "Manvi policy",
      "Capability boundary",
      "Local model servers",
      "Manvi system steward",
    ]) {
      expect(agents, heading).toContain(heading);
    }
    expect(agents).toContain('data-setting="manvi-policy"');
    expect(agents).toContain('data-setting="local-model-servers"');
    expect(agents).toContain('data-setting="manvi-steward"');
    expect(agents).toContain('id="manvi-section-harness"');
    expect(agents).toContain('id="manvi-section-model"');
    expect(agents).toContain('id="manvi-section-steward"');
    const plateIds = [...agents.matchAll(/id="([^"]*-manvi-plate)"/g)].map((m) => m[1]);
    expect(plateIds.length).toBeGreaterThanOrEqual(2);
    expect(new Set(plateIds).size).toBe(plateIds.length);
  });

  it("renders the External CLIs panel once, never again inside a Manvi card", () => {
    expect([...source.matchAll(/<ExternalToolsPanel\b/g)]).toHaveLength(1);
    expect(source).toContain('if (tool === "manvi") void harnessStore.reconnect()');
  });

  it("closes itself when a Manvi shortcut navigates the app behind it", () => {
    expect(source).toContain("<ManviConnection onNavigate={() => onClose?.()} />");
  });

  it("finds the cards by the words a reader would type", () => {
    for (const query of ["manvi", "policy", "model servers", "capability", "steward"]) {
      const result = matchSettings(query);
      const hits = result.settings.filter((id) =>
        ["manvi-policy", "local-model-servers", "manvi-steward"].includes(id),
      );
      expect(hits.length, query).toBeGreaterThan(0);
    }
    expect(matchSettings("model servers").settings).toContain("local-model-servers");
    expect(matchSettings("capability").settings).toContain("manvi-policy");
    expect(matchSettings("policy").settings).toContain("manvi-policy");
    expect(matchSettings("steward").settings).toContain("manvi-steward");
  });
});

describe("SettingsModal Manvi deep links", () => {
  it("takes only requests for Settings, on open and while open", () => {
    expect(source).toContain('takeManviFocusFor("settings")');
    const effect = source.slice(source.indexOf("if ($manviFocusRequest === null"));
    expect(effect.slice(0, 220)).toContain("!isOpen");
  });

  it("opens the destination section with the search cleared before scrolling to the card", () => {
    const inOrder = (text: string, needles: readonly string[]) => {
      const order = needles.map((needle) => {
        const at = text.indexOf(needle);
        expect(at, needle).toBeGreaterThan(-1);
        return at;
      });
      expect(order).toEqual([...order].sort((a, b) => a - b));
    };
    const reveal = source.slice(
      source.indexOf("async function revealManviFocus"),
      source.indexOf("function groupTarget"),
    );
    inOrder(reveal, [
      'query = "";',
      "activeSection = destination.section;",
      "await tick();",
      "document.getElementById(manviSectionId(id))",
      "revealCard(card)",
    ]);
    // The scroll, focus and flash steps live in the shared reveal path.
    const card = source.slice(
      source.indexOf("function revealCard"),
      source.indexOf("async function revealManviFocus"),
    );
    inOrder(card, [
      "card.scrollIntoView({ block: \"start\" });",
      "card.focus({ preventScroll: true });",
      'card.classList.add("gp-focus-flash");',
      "window.setTimeout(clearFlash, 1600)",
    ]);
  });

  it("clears the flash and any pending re-alignment on close and on destroy", () => {
    expect(source).toContain("$effect(() => () => {\n    clearFlash();\n    clearRealign();");
    const close = source.slice(source.indexOf("if (!isOpen) {\n      clearFlash();"));
    expect(close.slice(0, 80)).toContain("clearRealign");
  });
});

describe("SettingsModal native rendering switches", () => {
  const MAC = {
    os: "macos",
    dock_hiding: true,
    browser_sessions: true,
    native_material: true,
    liquid_glass: true,
    high_refresh: true,
  } as const;

  /** The opening tag of one setting row, so the assertion reads that row and not a neighbour. */
  function rowTag(body: string, id: string): string {
    const start = body.indexOf(`data-setting="${id}"`);
    expect(start, `no row for ${id}`).toBeGreaterThan(-1);
    const open = body.lastIndexOf("<", start);
    return body.slice(open, body.indexOf(">", start) + 1);
  }

  const isHidden = (tag: string) => /\shidden(\s|=|>|$)/.test(tag);

  it.each([
    ["native-glass", "Use the Liquid Glass window material"],
    ["high-refresh", "Render the interface above 60 Hz"],
  ])("shows %s on a host that has the code, switched off", (id, label) => {
    resetHostPlatformForTests({ ...MAC });
    const body = open();
    expect(isHidden(rowTag(body, id))).toBe(false);
    const at = body.indexOf(`aria-label="${label}"`);
    expect(at, `no switch named "${label}"`).toBeGreaterThan(-1);
    const tag = body.slice(body.lastIndexOf("<", at), body.indexOf(">", at) + 1);
    expect(tag).toContain('aria-checked="false"');
  });

  it("hides each switch by its own capability, not by the OS name", () => {
    resetHostPlatformForTests({ ...MAC, liquid_glass: false });
    let body = open();
    expect(isHidden(rowTag(body, "native-glass"))).toBe(true);
    expect(isHidden(rowTag(body, "high-refresh"))).toBe(false);

    resetHostPlatformForTests({ ...MAC, high_refresh: false });
    body = open();
    expect(isHidden(rowTag(body, "native-glass"))).toBe(false);
    expect(isHidden(rowTag(body, "high-refresh"))).toBe(true);
  });

  it("hides both on a host without them, whatever the user agent says", () => {
    resetHostPlatformForTests({ ...MAC, os: "windows", liquid_glass: false, high_refresh: false, native_material: false });
    const body = open();
    expect(isHidden(rowTag(body, "native-glass"))).toBe(true);
    expect(isHidden(rowTag(body, "high-refresh"))).toBe(true);
  });

  it("says each is off until turned on, and names the private WebKit switch behind 120 Hz", () => {
    const rows = prose(appearanceSource);
    resetHostPlatformForTests({ ...MAC });
    expect(open()).toContain("Needs macOS 26 or later");
    // Liquid Glass is public AppKit (NSGlassEffectView); only the frame-rate
    // switch is private, and the copy must not claim otherwise for either.
    expect(rows).toContain("private WebKit switch");
    expect(rows).not.toContain("private macOS window API");
    expect(rows.match(/stays off unless you turn it on/g)).toHaveLength(2);
  });

  it("never draws a refusal as in effect", () => {
    // Three states and no fourth: pending, in effect, refused with a reason.
    const rows = prose(appearanceSource);
    expect(rows).toContain('data-native-outcome="pending"');
    expect(rows).toContain('data-native-outcome="active"');
    expect(rows).toContain('data-native-outcome="refused"');
    expect(rows).toContain('data-native-outcome="restart"');
    // The refusal branch is tested first, so a restart note never hides it.
    expect(rows.indexOf("{#if asked && answer !== null && !answer.active}")).toBeGreaterThan(-1);
    expect(rows.indexOf("{#if asked && answer !== null && !answer.active}")).toBeLessThan(rows.indexOf("{:else if restartNote !== null}"));
    expect(rows).toContain("{#if answer === null}");
  });
});

describe("SettingsModal Privacy & Permissions panel", () => {
  const body = open();
  const permissions = panel(body, "permissions");

  it("renders all four privacy and permissions catalog sections inside the permissions panel", () => {
    for (const id of [
      "permissions-environment",
      "permissions-macos",
      "permissions-repo-trust",
      "permissions-privacy-label",
    ]) {
      expect(permissions, `missing ${id}`).toContain(`data-setting="${id}"`);
    }
    expect(permissions).toContain("App install &amp; signing identity");
    expect(permissions).toContain("Operating system permissions");
    expect(permissions).toContain("Trusted repositories");
    expect(permissions).toContain("What Waylode never requests");
  });

  it("matches all four permissions controls through the search catalog and wires waylode:open-settings", () => {
    for (const [query, expectedId] of [
      ["translocation", "permissions-environment"],
      ["full disk access", "permissions-macos"],
      ["trusted repositories", "permissions-repo-trust"],
      ["camera", "permissions-privacy-label"],
    ] as const) {
      const result = matchSettings(query);
      expect(result.settings, query).toContain(expectedId);
      expect(result.sections, query).toContain("permissions");
    }
    expect(source).toContain('window.addEventListener("waylode:open-settings"');
    expect(source).toContain("requestedSection = null");
  });
});

describe("SettingsModal Updates panel", () => {
  const body = open();
  const updates = panel(body, "updates");

  it("renders installed version, build channel, and last-checked metadata without adding catalog-untracked data-setting rows", () => {
    expect(updates).toContain("data-installed-version");
    expect(updates).toContain("Last checked:");
    expect(updates).toContain('data-setting="update-check"');
    expect(updates).toContain('data-setting="update-betas"');
    expect(updates).toContain('data-setting="update-now"');
  });

  it("wires manual bypass, channel-change reset, failed releases-page fallback, skip action, and SHA-256 install guidance", () => {
    expect(source).toContain("checkForAppUpdate({ manual: true })");
    expect(source).toContain("if (activeUpdateChannel !== expectedChannel) return;");
    expect(source).toContain("updateBusy = $derived(checkingUpdate || $updateCheckInFlight)");
    expect(source).toContain("Open releases page");
    expect(source).toContain("Skip this version");
    expect(source).toContain("{#if updateOpenError}");
    expect(source).toContain("describeInstallGuidance");
    expect(source).toContain("formatChecksumsCommand");
    expect(source).toContain("SHA256SUMS.txt");
  });

  const updatesPanelFor = (
    install_kind: InstallKind,
    self_swap_supported: boolean,
    extras: { rollback_available?: boolean; rollback_version?: string } = {},
  ) => {
    updaterChannelStatus.set({
      current_version: "1.0.0",
      channel: "oss-stable",
      track: "oss",
      config_path: "/tmp/channel.json",
      ptyd_preserves_terminals: true,
      install_kind,
      self_swap_supported,
      staged_version: "1.1.0",
      rollback_available: extras.rollback_available ?? false,
      rollback_version: extras.rollback_version,
    });
    try {
      return panel(open(), "updates");
    } finally {
      updaterChannelStatus.set(null);
    }
  };
  const inPlaceActions = ["stage", "readiness", "apply", "rollback"];

  it.each([
    ["mac_os_app_bundle", false],
    ["mac_os_app_bundle", true],
    ["mac_os_translocated", false],
    ["windows_nsis", false],
    ["windows_msi", false],
    ["linux_app_image", false],
    ["package_managed_deb", false],
    ["package_managed_rpm", false],
    ["unknown", false],
  ] as const)("shows %s (self_swap_supported %s) the release page and no apply button", (kind, supported) => {
    const shown = updatesPanelFor(kind, supported);
    for (const action of inPlaceActions) expect(shown, action).not.toContain(`data-updater-action="${action}"`);
    expect(shown).not.toContain("Apply staged update");
    expect(shown).not.toContain("staged v1.1.0");
    expect(shown).toContain('data-updater-action="release-page"');
  });

  it("shows no apply button before the install kind is known", () => {
    expect(updates).not.toContain("Apply staged update");
    expect(updates).toContain('data-updater-action="release-page"');
  });

  it("renders Signed in-app updater card with OSS-only channels, ptyd preservation note, and staged controls without Labs channels", () => {
    const updates = updatesPanelFor("linux_headless_suite", true);
    expect(updates).toContain('data-setting="update-oss-updater"');
    expect(updates).toContain('data-updater-panel="oss"');
    expect(updates).toContain("Signed in-app updater");
    expect(updates).toContain('data-updater-channel="oss-stable"');
    expect(updates).toContain('data-updater-channel="oss-beta"');
    expect(updates).not.toContain("labs-stable");
    expect(updates).not.toContain("labs-beta");
    expect(updates).toContain("waylode-ptyd preserves terminal sessions across restart.");
    expect(updates).toContain('data-updater-action="stage"');
    expect(updates).toContain('data-updater-action="readiness"');
    expect(updates).toContain('data-updater-action="apply"');
    expect(updates).toContain('data-updater-action="rollback"');
  });

  it("disables Rollback last swap unless rollback_available is true on linux_headless_suite", () => {
    const withoutBackup = updatesPanelFor("linux_headless_suite", true, {
      rollback_available: false,
    });
    const disabledTag = withoutBackup.match(/<button[^>]*data-updater-action="rollback"[^>]*>/)?.[0] ?? "";
    expect(disabledTag).toContain("disabled");

    const withBackup = updatesPanelFor("linux_headless_suite", true, {
      rollback_available: true,
      rollback_version: "0.9.9",
    });
    const enabledTag = withBackup.match(/<button[^>]*data-updater-action="rollback"[^>]*>/)?.[0] ?? "";
    expect(enabledTag).not.toBe("");
    expect(enabledTag).not.toContain("disabled");
  });

  it("routes Include beta releases through switchUpdaterChannel, syncs Rust channel status, resets Rust channel, and confirms destructive rollback", () => {
    // Include beta releases toggle routes through switchUpdaterChannel (not directly to interfaceStore).
    const betaBlock = source.slice(
      source.indexOf('data-setting="update-betas"'),
      source.indexOf('data-setting="update-now"'),
    );
    expect(betaBlock).toContain('switchUpdaterChannel(next ? "oss-beta" : "oss-stable")');
    expect(betaBlock).not.toContain("interfaceStore.setIncludeBetaUpdates");

    // refreshUpdaterChannelInfo syncs interfaceStore.includeBetaUpdates from Rust.
    const refreshFn = source.slice(
      source.indexOf("async function refreshUpdaterChannelInfo()"),
      source.indexOf("async function switchUpdaterChannel("),
    );
    expect(refreshFn).toContain("interfaceStore.setIncludeBetaUpdates(isBeta)");

    // Updates section reset switches Rust channel back to oss-stable alongside checkForUpdates.
    const resetFn = source.slice(
      source.indexOf("async function resetSettingsSection("),
      source.indexOf("async function runManualUpdateCheck("),
    );
    expect(resetFn).toContain('sectionId === "updates"');
    expect(resetFn).toContain('switchUpdaterChannel("oss-stable")');

    // Rollback requires destructive askConfirm naming rollback_version before calling rollbackLastUpdateSwap().
    const rollbackFn = source.slice(
      source.indexOf("async function runRollbackLastSwap()"),
      source.indexOf("async function resetSettingsSection("),
    );
    expect(rollbackFn).toContain("if (rollbackDisabled) return;");
    expect(rollbackFn).toContain("askConfirm({");
    expect(rollbackFn).toContain("destructive: true");
    expect(rollbackFn).toContain("updaterChannelInfo?.rollback_version");
    expect(rollbackFn.indexOf("askConfirm({")).toBeLessThan(rollbackFn.indexOf("rollbackLastUpdateSwap()"));

    // OSS updater panel is wrapped in data-setting="update-oss-updater" and included in parent section gate.
    expect(source).toContain('hidden={!any(["update-check", "update-betas", "update-now", "update-oss-updater"])}');
    expect(source).toContain('<div data-setting="update-oss-updater" hidden={!shown("update-oss-updater")}>');
  });

  it("wires all updaterClient operations, self-swap and readiness gating, and GitHub Releases error fallback", () => {
    expect(source).toContain("getUpdaterChannelStatus");
    expect(source).toContain("setUpdaterChannel");
    expect(source).toContain("stageVerifiedUpdate");
    expect(source).toContain("getUpdaterReadiness");
    expect(source).toContain("applyStagedUpdate");
    expect(source).toContain("rollbackLastUpdateSwap");
    expect(source).toContain("onUpdaterStatusChanged");
    expect(source).toContain("updateChannelMatches");
    expect(source).toContain("canUpdateInPlace(updaterChannelInfo)");
    expect(source).toContain("applyStagedDisabled");
    expect(source).toContain("updaterReadiness?.ready_to_restart === false");
    expect(source).toContain("Open GitHub Releases");
  });
});

describe("SettingsModal Keep Awake panel", () => {
  it("mounts AwakeSettings under the awake section and gates all entries on macos", () => {
    expect(source).toContain('entry.id === "awake"');
    expect(source).toContain("<AwakeSettings");
    const awakeEntries = SETTINGS_CATALOG.filter((entry) => entry.section === "awake");
    expect(awakeEntries.length).toBeGreaterThanOrEqual(10);
    for (const entry of awakeEntries) {
      expect(entry.requires, entry.id).toBe("macos");
    }

    resetHostPlatformForTests({
      os: "macos",
      dock_hiding: true,
      browser_sessions: true,
      native_material: true,
      liquid_glass: false,
      high_refresh: false,
    });
    const awakePanel = panel(open(), "awake");
    expect(awakePanel).toContain("Use on a stable, well-ventilated surface");
    for (const entry of awakeEntries) {
      expect(awakePanel).toContain(`data-setting="${entry.id}"`);
    }
    resetHostPlatformForTests();
  });
});

describe("SettingsModal group pills and rail tooltips", () => {
  const body = open();
  const sectionOf = new Map(SETTINGS_CATALOG.map((entry) => [entry.id, entry.section]));
  /** Each file's `data-setting` ids in source order; a page's rows all live in one file. */
  const stampedIn = (text: string) =>
    [...withoutComments(text).matchAll(/data-setting="([^"]+)"/g)].map((m) => m[1]);
  const stampedOrder = [source, appearanceSource, permissionsSource, awakeSource].flatMap(stampedIn);

  it.each(SETTINGS_SECTIONS.map((entry) => [entry.id] as const))(
    "walks %s's groups in the order the page draws its rows",
    (id) => {
      const fromGroups = SETTINGS_GROUPS.filter((group) => group.section === id).flatMap(
        (group) => group.settings,
      );
      const onPage = stampedOrder.filter((setting) => sectionOf.get(setting) === id);
      expect(fromGroups).toEqual(onPage);
    },
  );

  it("puts a pill per group of the open page above the scroller, each with its settings as hover text", () => {
    const start = body.indexOf('data-settings-groups="appearance"');
    expect(start).toBeGreaterThan(-1);
    const nav = body.slice(start, body.indexOf("</nav>", start));
    for (const label of ["Theme and wallpaper", "Type", "Density", "Interface"]) {
      expect(nav, label).toContain(asRendered(label));
    }
    expect(nav).toContain(asRendered("Type\n• Text size\n• Interface font\n• Code font"));
    // Outside the scroller, so it stays in view while the page scrolls.
    expect(start).toBeLessThan(body.indexOf("data-dialog-body"));
    // One bar, for the open page only.
    expect(body.match(/data-settings-groups=/g) ?? []).toHaveLength(1);
  });

  it("marks no pill current until the page has been measured", () => {
    // The server render cannot measure; the browser harness checks the marking.
    expect(body).not.toContain('aria-current="true"');
    expect(source).toContain('aria-current={current ? "true" : undefined}');
  });

  it("splits Terminal and Profiles into a row per card, each still lazily loaded", () => {
    for (const [id, part] of [
      ["terminal-dock", "dock"],
      ["terminal-type", "type"],
      ["terminal-input", "input"],
      ["profiles-presets", "presets"],
      ["profiles-portable", "portable"],
    ] as const) {
      const row = source.slice(source.indexOf(`data-setting="${id}"`));
      expect(row.slice(0, row.indexOf("</div>")), id).toContain(`props={{ part: "${part}" }}`);
    }
    const browser = source.slice(source.indexOf('data-setting="terminal-browser"'));
    expect(browser.slice(0, browser.indexOf("</div>"))).toContain("load={loadBrowserSection}");
    expect(SETTINGS_GROUPS.filter((group) => group.section === "terminal")).toHaveLength(4);
    expect(SETTINGS_GROUPS.filter((group) => group.section === "profiles")).toHaveLength(3);
    expect(source).toMatch(/data-setting="profiles-folder"[\s\S]{0,160}load=\{loadFolderSyncSection\}/);
  });

  it("lists a page's groups and settings in its rail tab's tooltip", () => {
    const tab = body.slice(body.indexOf('id="settings-tab-graph"'));
    const tag = tab.slice(0, tab.indexOf(">"));
    expect(tag).toContain(
      asRendered(
        "Commit graph\nGraph: Graph width, Refs drawn, Commit order, Branch columns, Branch & remote cap, Collapse linear runs\nAuthors: Author avatars, GitHub profile pictures",
      ),
    );
  });

  it("jumps through the shared reveal path, without an attribute selector that would read as a row", () => {
    const fn = source.slice(source.indexOf("function groupTarget"), source.indexOf("// --- where the reader is"));
    expect(fn).toContain("revealCard(target)");
    expect(fn).toContain("el.dataset.setting === first");
    // The dialog is itself a gp-card: the card search must stop at the panel.
    expect(fn).toContain("panelEl.contains(card)");
    const manvi = source.slice(source.indexOf("async function revealManviFocus"), source.indexOf("function groupTarget"));
    expect(manvi).toContain("revealCard(card)");
  });

  it("reveals targeted setting cards via openDestination when waylode:open-settings carries a setting", () => {
    const dest = source.slice(source.indexOf("async function openDestination"), source.indexOf("function groupTarget"));
    expect(dest).toContain("await tick()");
    expect(dest).toContain("settingCard(section, setting)");
    expect(dest).toContain("revealCard(card)");
    expect(source).toContain("requestedSetting = null");
    expect(source).toContain("void openDestination(section, setting)");
  });
});

describe("SettingsModal custom editor template", () => {
  it("re-syncs from the saved preference only when that preference changes", () => {
    // A bare `$interfaceStore.preferredEditor` in the effect re-ran it on every
    // preference write and put the saved template back over one being typed.
    expect(source).toContain("const preferredEditor = $derived($interfaceStore.preferredEditor);");
    const at = source.indexOf("    const pref = preferredEditor;");
    expect(at).toBeGreaterThan(-1);
    const effect = source.slice(source.lastIndexOf("$effect(() => {", at), source.indexOf("\n  });\n", at));
    expect(effect).not.toContain("$interfaceStore");
  });
});

describe("Bulk reset Undo toast wiring", () => {
  it("routes Reset section in SettingsModal through resetSectionWithUndo", () => {
    expect(source).toContain("resetSectionWithUndo(entry.label, SECTION_RESET_FIELDS[entry.id]!)");
    expect(source).not.toContain("onclick={() => interfaceStore.resetSection(");
  });

  it("routes Reset appearance in AppearanceSettings through resetAppearanceWithUndo", () => {
    expect(appearanceSource).toContain("onclick={() => resetAppearanceWithUndo()}");
    expect(appearanceSource).not.toContain("interfaceStore.resetAppearance()");
  });
});
