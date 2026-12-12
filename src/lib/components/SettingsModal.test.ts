import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import SettingsModal from "./SettingsModal.svelte";
import {
  ADVANCED_SETTINGS_SECTIONS,
  PRIMARY_SETTINGS_SECTIONS,
  SETTINGS_SECTIONS,
} from "../ui/settingsSections";
import { SETTINGS_CATALOG, matchSettings } from "../ui/settingsCatalog";
import { SETTINGS_GROUPS } from "../ui/settingsGroups";
import TerminalSettingsSection from "./settings/TerminalSettingsSection.svelte";
import { ACCENTS } from "../ui/accents";
import { TAB_WIDTHS } from "../ui/codeDisplay";
import { VIEW_TABS } from "../repos/persist";
import { viewNavItemFor } from "../views/viewNav";
import { resetHostPlatformForTests } from "../stores/platformStore";
import { fallbackHostPlatform } from "../platform";
import { MANVI_FOCUS_LIST } from "../ui/manviFocus";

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
const remoteSource = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "RemoteControlSettings.svelte"),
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

  it.each(PRIMARY_SETTINGS_SECTIONS.map((entry) => [entry.id, entry.label] as const))(
    "gives primary category %s a rail tab and a panel it controls",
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

  it("keeps Advanced categories collapsed by default with a disclosure toggle and count", () => {
    expect(body).toContain('data-testid="settings-advanced-toggle"');
    expect(body).toContain('aria-expanded="false"');
    expect(body).toContain('data-testid="settings-advanced-count"');
    for (const entry of ADVANCED_SETTINGS_SECTIONS) {
      expect(body).not.toContain(`id="settings-tab-${entry.id}"`);
      expect(body).toContain(`id="settings-panel-${entry.id}"`);
    }
  });

  it("expands Advanced categories when opened with an advanced requestedSection", () => {
    const expanded = render(SettingsModal, {
      props: { isOpen: true, requestedSection: "awake" },
    }).body;
    expect(expanded).toContain('aria-expanded="true"');
    for (const entry of ADVANCED_SETTINGS_SECTIONS) {
      expect(expanded).toContain(`id="settings-tab-${entry.id}"`);
      expect(expanded).toContain(`aria-controls="settings-panel-${entry.id}"`);
      expect(expanded).toContain(asRendered(entry.label));
    }
  });

  it("shows exactly one panel at a time", () => {
    const visible = SETTINGS_SECTIONS.filter((entry) => {
      const chunk = panel(body, entry.id);
      const tag = chunk.slice(0, chunk.indexOf(">"));
      return !/\shidden(\s|=|$)/.test(tag);
    });
    expect(visible.map((entry) => entry.id)).toEqual(["appearance"]);
  });

  it("names the dialog through its heading rather than a duplicate label", () => {
    const labelledBy = /aria-labelledby="([^"]+)"/.exec(body)?.[1];
    expect(labelledBy).toBeTruthy();
    expect(body).toContain(`id="${labelledBy}"`);
    expect(body).not.toContain('aria-label="Settings"');
  });
});

describe("SettingsModal layout options", () => {
  const body = open();

  it("offers the chrome the main window can drop", () => {
    const layout = panel(body, "workspace");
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
    const layout = panel(body, "workspace");
    expect(layout).toContain("parked merge or rebase");
    expect(layout).toContain("unresolved");
    expect(layout).toContain("watcher");
  });

  it("offers every status-bar and diagnostics choice, with the defaults selected", () => {
    const layout = panel(body, "workspace");
    for (const label of ["Full", "Compact", "Hidden", "Always", "When recorded", "Automatic", "Icons only"]) {
      expect(layout, `missing option ${label}`).toContain(`>${label}`);
    }
    const pressed = [...layout.matchAll(/aria-pressed="true"[^>]*>\s*([^<]*?)\s*</g)].map(
      (match) => match[1],
    );
    expect(pressed.sort()).toEqual(["Always", "Automatic", "Full", "Left", "Only code files"]);
  });
});

describe("SettingsModal view visibility", () => {
  const body = open();

  it("offers a checkbox for every registered view", () => {
    const views = panel(body, "workspace");
    for (const tab of VIEW_TABS) {
      const label = viewNavItemFor(tab)?.label;
      expect(label, `no nav item for ${tab}`).toBeTruthy();
      expect(views, `no checkbox for ${tab}`).toContain(
        `aria-label="Show ${label} in the header"`,
      );
    }
    // Nothing is hidden by default, so every box renders checked.
    expect(views).not.toContain('type="checkbox" checked={false}');
    expect(views).toContain('data-setting="features-hide"');
  });

  it("states that hiding a view is cosmetic, not a loss of access", () => {
    const views = panel(body, "workspace");
    expect(views).toContain("command palette");
    expect(views).toContain("View menu");
    expect(views).toContain("Work reappears");
  });
});

describe("SettingsModal automatic GitHub alerts", () => {
  it("offers checking GitHub alerts on launch, off by default, and names the gh CLI cost", () => {
    const analysis = panel(open(), "git-code");
    expect(analysis).toContain(
      'aria-label="Automatically check GitHub Dependabot and code scanning alerts when a repository opens"',
    );
    // Opt-in: the check spends the GitHub CLI's credentials and the network.
    expect(analysis).toContain("Off by default. When on, opening a repository uses the GitHub CLI");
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
    // Scoped to the Git & Code panel: the Keybindings & Sync panel also opens "Off by
    // default", and an unscoped assertion passed with this copy deleted.
    const analysis = panel(open(), "git-code");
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
  const stamped = [
    ...(source + appearanceSource + permissionsSource + awakeSource + remoteSource).matchAll(
      /data-setting="([^"]+)"/g,
    ),
  ].map((m) => m[1]);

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
    expect(nestedSettings(remoteSource)).toEqual([]);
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
    resetHostPlatformForTests({
      os: "macos",
      dock_hiding: true,
      browser_sessions: true,
      native_material: true,
      liquid_glass: true,
      high_refresh: true,
      keep_awake: true,
      macos_bundle_trust: true,
      pty_host_daemon: true,
      agent_op_hooks: true,
    });
    const body = open();
    for (const entry of SETTINGS_CATALOG) {
      expect(
        panel(body, entry.section),
        `${entry.id} is not inside the ${entry.section} panel`,
      ).toContain(`data-setting="${entry.id}"`);
    }
    resetHostPlatformForTests();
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
        prose(source + appearanceSource + permissionsSource + awakeSource + remoteSource),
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
      // Every unselected visible primary tab, the dialog container itself, and the Settings Manvi
      // card anchors (programmatic focus targets for deep links, not tab stops).
      PRIMARY_SETTINGS_SECTIONS.length - 1 + 1 + settingsManviAnchors,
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
  const diff = panel(body, "git-code");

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
    const diffCard = diff.slice(
      diff.indexOf('data-setting="diff-layout"'),
      diff.indexOf('data-setting="tab-width"'),
    );
    expect(diffCard).toContain('aria-label="Open diffs with word wrap on"');
    expect(diffCard).toContain('aria-label="Open diffs with syntax highlighting on"');
    expect(diffCard).toContain(
      'aria-label="Open repositories with whitespace-only changes ignored"',
    );
    // Wrap off, syntax on, whitespace off — one switch checked of the three.
    const switches = diffCard.match(/role="switch"[^>]*aria-checked="(true|false)"/g) ?? [];
    expect(switches).toHaveLength(3);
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
    keep_awake: true,
    macos_bundle_trust: true,
    pty_host_daemon: true,
    agent_op_hooks: true,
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

describe("SettingsModal System & Privacy panel", () => {
  it("renders all four privacy and permissions catalog sections plus import/support inside system-privacy on macOS", () => {
    resetHostPlatformForTests({
      os: "macos",
      dock_hiding: true,
      browser_sessions: true,
      native_material: true,
      liquid_glass: false,
      high_refresh: false,
      keep_awake: true,
      macos_bundle_trust: true,
      pty_host_daemon: true,
      agent_op_hooks: true,
    });
    const body = open();
    const permissions = panel(body, "system-privacy");
    const agents = panel(body, "agents");
    const hostLoad = panel(body, "host-load");
    for (const id of [
      "permissions-environment",
      "permissions-macos",
      "permissions-repo-trust",
      "permissions-privacy-label",
      "workspace-importer",
      "diagnostics-bundle",
      "audit-export",
      "crash-reports",
    ]) {
      expect(permissions, `missing ${id}`).toContain(`data-setting="${id}"`);
    }
    for (const movedId of ["workspace-importer", "diagnostics-bundle", "crash-reports", "lappi", "host-load", "watch-scope"]) {
      expect(agents, `${movedId} should not remain in agents`).not.toContain(`data-setting="${movedId}"`);
    }
    for (const advancedId of ["lappi", "host-load", "watch-scope"]) {
      expect(hostLoad, `missing ${advancedId} in host-load`).toContain(`data-setting="${advancedId}"`);
    }
    expect(permissions).toContain("App install &amp; signing identity");
    expect(permissions).toContain("Operating system permissions");
    expect(permissions).toContain("Trusted repositories");
    expect(permissions).toContain("What Waylode never requests");
    resetHostPlatformForTests();
  });

  it("renders Windows-accurate Privacy & Permissions copy and Keep Awake macOS-only rail badge", () => {
    resetHostPlatformForTests({
      os: "windows",
      dock_hiding: false,
      browser_sessions: false,
      native_material: false,
      liquid_glass: false,
      high_refresh: false,
      keep_awake: false,
      macos_bundle_trust: false,
      pty_host_daemon: false,
      agent_op_hooks: false,
    });
    const body = open();
    const permissions = panel(body, "system-privacy");
    // Keep Awake sits under Advanced, so its rail entry (and the badge on it)
    // is drawn once that disclosure is open.
    const advanced = render(SettingsModal, { props: { isOpen: true, requestedSection: "awake" } }).body;
    expect(advanced).toContain('data-testid="settings-rail-badge-awake"');
    expect(advanced).toContain("macOS only");
    expect(permissions).toContain(
      "Host executable location, folder permissions, trusted repositories, and notification availability on Windows.",
    );
    expect(permissions).toContain("App installation");
    expect(permissions).not.toContain("App install &amp; signing identity");
    resetHostPlatformForTests();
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
      expect(result.sections, query).toContain("system-privacy");
    }
    expect(source).toContain('window.addEventListener("waylode:open-settings"');
    expect(source).toContain("requestedSection = null");
    const listenerStart = source.indexOf("const onOpenSettings = (event: Event) => {");
    const listenerEnd = source.indexOf('window.addEventListener("waylode:open-settings"', listenerStart);
    expect(listenerStart).toBeGreaterThan(-1);
    expect(source.slice(listenerStart, listenerEnd)).toContain("void navigateToSection(section);");
    // The listener resolves the section (legacy ids included) and ignores an
    // unknown one before it clears the search.
    const navStart = source.indexOf("async function navigateToSection(raw: unknown) {");
    expect(navStart).toBeGreaterThan(-1);
    const navBody = source.slice(navStart, source.indexOf("\n  }\n", navStart));
    expect(navBody).toContain("if (!resolved) return;");
    expect(navBody.indexOf("if (!resolved) return;")).toBeLessThan(navBody.indexOf('query = ""'));
  });
});

describe("SettingsModal Updates panel", () => {
  const body = open();
  const updates = panel(body, "keybindings-sync");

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
      keep_awake: true,
      macos_bundle_trust: true,
      pty_host_daemon: true,
      agent_op_hooks: true,
    });
    const awakePanel = panel(open(), "awake");
    expect(awakePanel).toContain("Use on a stable, well-ventilated surface");
    for (const entry of awakeEntries) {
      expect(awakePanel).toContain(`data-setting="${entry.id}"`);
    }
    resetHostPlatformForTests();
  });

  it("mounts RemoteControlSettings under the remote section with all controls and no macOS-only gate", () => {
    const remoteEntries = SETTINGS_CATALOG.filter((entry) => entry.section === "remote");
    expect(remoteEntries.length).toBeGreaterThanOrEqual(6);
    expect(source).toContain("<RemoteControlSettings");
    for (const entry of remoteEntries) {
      expect(entry.requires, `${entry.id} should be cross-platform`).toBeUndefined();
    }
    const remotePanel = panel(open(), "remote");
    expect(remotePanel).toContain("wayloded --relay");
    expect(remotePanel).toContain("OS Keychain Trust Anchors");
    expect(remotePanel).toContain("Per-session interactive terminal input consent leases");
    for (const entry of remoteEntries) {
      expect(remotePanel).toContain(`data-setting="${entry.id}"`);
    }
  });
});

describe("SettingsModal group pills and rail tooltips", () => {
  const body = open();

  it.each(SETTINGS_SECTIONS.map((entry) => [entry.id] as const))(
    "walks %s's groups in the order the page draws its rows",
    (id) => {
      const fromGroups = SETTINGS_GROUPS.filter((group) => group.section === id).flatMap(
        (group) => group.settings,
      );
      // Keep Awake draws its rows only on a host that supports it.
      let page = body;
      if (id === "awake") {
        resetHostPlatformForTests({ ...fallbackHostPlatform(), os: "macos", keep_awake: true });
        try {
          page = open();
        } finally {
          resetHostPlatformForTests();
        }
      }
      const onPage = [
        ...new Set([...panel(page, id).matchAll(/data-setting="([^"]+)"/g)].map((m) => m[1])),
      ];
      expect(fromGroups).toEqual(onPage);
    },
  );

  it("puts a pill per group of the open page above the scroller, each with its settings as hover text", () => {
    expect(SETTINGS_GROUPS.filter((group) => group.section === "appearance")).toHaveLength(9);
    const start = body.indexOf('data-settings-groups="appearance"');
    expect(start).toBeGreaterThan(-1);
    const nav = body.slice(start, body.indexOf("</nav>", start));
    for (const label of ["Theme and wallpaper", "Brand mark", "Colors", "Type", "Shape", "Motion", "Density", "Interface"]) {
      expect(nav, label).toContain(asRendered(label));
    }
    expect(nav).not.toContain("Terminal");
    expect(nav).toContain(asRendered("Type\n• Text size\n• Interface font\n• Code font"));
    // Outside the scroller, so it stays in view while the page scrolls.
    expect(start).toBeLessThan(body.lastIndexOf("data-dialog-body"));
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
      ["terminal-display", "display"],
      ["terminal-type", "type"],
      ["terminal-input", "input"],
      ["profiles-presets", "presets"],
      ["profiles-portable", "portable"],
    ] as const) {
      const row = source.slice(source.indexOf(`data-setting="${id}"`));
      expect(row.slice(0, row.indexOf("</div>")), id).toContain(`props={{ part: "${part}" }}`);
    }
    expect(SETTINGS_GROUPS.filter((group) => group.section === "terminal")).toHaveLength(4);
    expect(SETTINGS_GROUPS.filter((group) => group.section === "keybindings-sync")).toHaveLength(5);
  });

  it("lists a page's groups and settings in its rail tab's tooltip", () => {
    const tab = body.slice(body.indexOf('id="settings-tab-git-code"'));
    const tag = tab.slice(0, tab.indexOf(">"));
    expect(tag).toContain(
      asRendered("Git & Code\nGraph: Graph width, Refs drawn\nAuthors: Author avatars, GitHub profile pictures"),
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
});

describe("SettingsModal canonical Terminal section", () => {
  const body = open();

  it("keeps terminal preferences out of Appearance and owns them, with scrollback presets, in Terminal", () => {
    const appearance = panel(body, "appearance");
    expect(appearance).not.toContain('data-group="terminal"');
    for (const id of [
      "terminal-screen-reader",
      "terminal-gpu",
      "terminal-option-as-meta",
      "terminal-smooth-wheel",
      "terminal-copy-on-select",
      "terminal-agent-composer",
      "terminal-scrollback",
    ]) {
      expect(appearance).not.toContain(`data-setting="${id}"`);
    }

    const typeBody = render(TerminalSettingsSection, { props: { part: "type" } }).body;
    expect(typeBody).toContain('aria-label="Shell terminal scrollback presets"');
    expect(typeBody).toContain('aria-label="Agent terminal scrollback presets"');
    expect(typeBody).toContain("5,000");

    const scrollbackHits = matchSettings("scrollback");
    expect(scrollbackHits.sections).toContain("terminal");
    expect(scrollbackHits.sections).not.toContain("appearance");
    expect(scrollbackHits.settings).toContain("terminal-type");
    expect(scrollbackHits.settings).not.toContain("terminal-scrollback");
  });
});

describe("SettingsModal default clone directory", () => {
  it("exposes default-clone-dir in the Git & Code panel with folder picker and clear support", () => {
    const body = open();
    const gitCode = panel(body, "git-code");
    expect(gitCode).toContain('data-setting="default-clone-dir"');
    expect(gitCode).toContain('aria-label="Default clone directory"');
    expect(source).toContain('invoke<string | null>("cmd_pick_folder")');
    expect(source).toContain("interfaceStore.setDefaultCloneDir");
    expect(matchSettings("default clone directory").settings).toContain("default-clone-dir");
  });
});
