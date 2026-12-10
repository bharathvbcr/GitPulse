import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import StatusPopover from "./StatusPopover.svelte";
import { sendableMenuState } from "./menuContract";
import { statusFixture } from "../../../harness/statusFixtures";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "StatusPopover.svelte"),
  "utf8",
);

describe("compact status popover", () => {
  it("matches the reference's three-card first glance and keeps secondary controls behind Details", () => {
    const { body } = render(StatusPopover, { props: { snapshot: statusFixture("changes"), onaction: () => {} } });
    expect(body.match(/class="metric\s/g)).toHaveLength(3);
    expect(body).toContain("fetched 4 min ago");
    expect(body).toContain('class="caption');
    expect(body).not.toContain('>last fetch<');
    expect(body).not.toContain("Stashes");
    expect(body).not.toContain('aria-label="Go"');
    expect(body).not.toContain('aria-label="Tools"');
    expect(body).not.toContain('aria-label="Command palette"');
    expect(body).not.toContain("4 of 12 staged");
  });
  it("projects per-repo badges into the switcher fixture", () => {
    const snapshot = statusFixture("changes");
    expect(snapshot.repositories[1]).toMatchObject({ changed: 3, conflicts: 1, busy: true });
  });
  it("surfaces never-fetched upstream state", () => {
    const { body } = render(StatusPopover, { props: { snapshot: statusFixture("never fetched"), onaction: () => {} } });
    expect(body).toContain("never fetched");
  });
  it("shows review metrics and the primary action without expanding the details", () => {
    const { body } = render(StatusPopover, { props: { snapshot: statusFixture("changes"), onaction: () => {} } });
    expect(body).toMatch(/Changed[\s\S]*?<strong[^>]*>(?:<!--[^>]*-->)*12(?:<!--[^>]*-->)*<\/strong>/);
    expect(body).toMatch(/Staged[\s\S]*?<strong[^>]*>(?:<!--[^>]*-->)*4(?:<!--[^>]*-->)*<\/strong>/);
    expect(body).toMatch(/Conflicts[\s\S]*?<strong[^>]*>(?:<!--[^>]*-->)*0(?:<!--[^>]*-->)*<\/strong>/);
    expect(body).not.toContain('aria-label="12 changed"');
    expect(body).not.toContain('aria-label="4 staged"');
    expect(body).not.toContain('aria-label="0 conflicts"');
    expect(body).not.toContain('aria-label="Choose repository"');
    expect(body).toContain(", choose repository");
    expect(body).toContain("Review changes");
    expect(body).toContain("ahead");
    expect(body).not.toContain('id="status-details"');
    expect(body).not.toContain("listed stashes");
  });
  it("keeps missing values distinct from a clean working tree", () => {
    const { body } = render(StatusPopover, { props: { snapshot: statusFixture("unavailable"), onaction: () => {} } });
    expect(body).toMatch(/Changed[\s\S]*?<span[^>]*class="sr-only"[^>]*>(?:<!--[^>]*-->)*Unknown(?:<!--[^>]*-->)*<\/span>(?:<!--[^>]*-->)*<span[^>]*aria-hidden="true"[^>]*>—<\/span>/);
    expect(body).not.toContain('aria-label="Unknown changed"');
    expect(body).toContain("Status unavailable");
    expect(body).toContain("Try again");
    expect(body).not.toContain("All changes committed");
  });
  it("offers a short first-open state instead of empty metric cards", () => {
    const { body } = render(StatusPopover, { props: { snapshot: statusFixture("empty"), onaction: () => {} } });
    expect(body).toContain("Open repository");
    expect(body).toContain("Clone repository");
    expect(body).not.toContain('aria-label="Working tree counts"');
  });
  it("surfaces urgent work in the headline while keeping shortcuts in the disclosure", () => {
    const busy = render(StatusPopover, { props: { snapshot: statusFixture("busy"), onaction: () => {} } }).body;
    expect(busy).toContain("Fetching…");
    expect(busy).not.toContain('aria-label="Workspace insights"');
    expect(busy).not.toContain("Push");
    expect(busy).not.toContain("Quick Commit");
    const parked = render(StatusPopover, { props: { snapshot: statusFixture("operation"), onaction: () => {} } }).body;
    expect(parked).toContain("Merge in progress — on main");
    expect(parked).not.toContain('aria-label="Command palette"');
  });
  it("uses the app's liquid blur glass in the native material mode", () => {
    // The material block should contain the hue field, glass fills, specular
    // edge treatment, and liquid-ease transitions so the popover reads as the
    // same glass surface language as the main workspace.
    const nativeBlock = source.slice(
      source.indexOf('[data-material="native"]'),
      source.indexOf("@supports"),
    );
    // Hue field (radial-gradient blobs matching .gp-shell in app.css).
    expect(nativeBlock).toContain("radial-gradient");
    expect(nativeBlock).toContain("--hue-a");
    expect(nativeBlock).toContain("--hue-gain");
    // Specular glass edge treatment (inset sheen + shade matching gp-glass).
    expect(nativeBlock).toContain("--glass-sheen-top");
    expect(nativeBlock).toContain("--glass-shade-bottom");
    expect(nativeBlock).toContain("inset 0 1px 0 var(--glass-sheen-top)");
    expect(nativeBlock).toContain("inset 0 -1px 0 var(--glass-shade-bottom)");
    // The panel alpha is a contrast floor, not a style knob, and this
    // assertion exists to stop it drifting down again. It read `.55` when the
    // glass landed — chosen as "not the old opaque .8" — which put the accent
    // tokens at 2.1-2.5:1 over a white or black desktop, against the 4.5:1
    // this popover has to hold anywhere it is opened. Solved against the model
    // in harness/statusChecks.ts, the minimum is .787 light / .795 dark, so .8
    // is the lowest round value that clears both. The glass is unaffected: the
    // hue field, sheen and tint above all still paint, and a fifth of the
    // desktop still shows through.
    expect(nativeBlock).toContain("--bg:rgb(var(--base) / .8)");
    // The inner cards sit ON the panel rather than on the desktop, so they are
    // free to stay thin — their backdrop is already the panel above.
    expect(nativeBlock).toContain("--surface:rgb(var(--card-base) / .4)");
    // Liquid-ease cubic-bezier on interactive elements.
    expect(nativeBlock).toContain("--liquid-ease:var(--gp-ease-effect)");
    expect(nativeBlock).toContain("scale(0.97)");
  });
  it("tunes the browser fixture from the same rules as the native material", () => {
    // The fixture used to carry its own copy of the glass ladder, and the copy
    // drifted: it had the base tuning but neither appearance arm, so in light
    // mode it drew the dark glass — a .05 sheen against the material's .7, a
    // black .22 shade against its .07 navy, .4 cards against .58, and the dark
    // hue blobs at twice the gain. Nothing caught it, because a fixture is
    // only ever compared against itself.
    //
    // So the invariant is structural rather than a list of values: every rule
    // that declares or reads a glass token has to name both materials — the
    // ladder, both appearance arms, the panel treatment and the inner cards,
    // five of them as this stands. Comments come out first: prose about one
    // material must not stand in for a selector that targets it. The preview's
    // CSS blur is the sole material-specific rule and is not in this file at
    // all: native's blur comes from the window server, and the fixture's
    // stand-in lives in harness/StatusPreview.svelte.
    const styles = source.slice(source.indexOf("<style>")).replace(/\/\*[\s\S]*?\*\//g, "");
    const tuned = [...styles.matchAll(/([^{}]+)\{([^}]*)\}/g)]
      .filter(([, selector, body]) => body.includes("--glass-") && selector.includes("data-material"))
      .map(([, selector]) => selector.replace(/\s+/g, " ").trim());
    expect(tuned.length).toBeGreaterThanOrEqual(3);
    for (const selector of tuned) {
      expect(selector).toContain('[data-material="native"]');
      expect(selector).toContain('[data-material="preview"]');
    }
  });
});

describe("status popover speaks the shared grammar", () => {
  const styles = source.slice(source.indexOf("<style>")).replace(/\/\*[\s\S]*?\*\//g, "");
  const markup = source.slice(0, source.indexOf("<style>"));

  it("paints every colour from a --c-* token", () => {
    expect(styles).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
    expect(styles).not.toMatch(/rgba?\(\s*\d/);
  });

  it("owns no scoped button, chip or icon-button class and no blur of its own", () => {
    for (const name of ["chip", "primary", "secondary", "icon-button", "detail-action", "details-toggle"]) {
      expect(styles, `.${name}`).not.toMatch(new RegExp(`\\.${name}\\b`));
    }
    expect(styles).not.toMatch(/[;{]\s*(?:-webkit-)?backdrop-filter:\s*(?!none)\S/);
  });

  it("gets its stylesheet from the window entry, not from inside the component", () => {
    expect(markup).not.toMatch(/import\s+["'][^"']*\.css["']/);
    const entry = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "../../status.ts"), "utf8");
    // status.css is unlayered and has to come last so its transparent body wins.
    expect(entry.indexOf('import "./app.css"')).toBeGreaterThan(-1);
    expect(entry.indexOf('import "./status.css"')).toBeGreaterThan(entry.indexOf('import "./app.css"'));
  });

  it("keeps the actions on gp-btn, gp-chip and gp-icon-btn with the test ids the harness uses", () => {
    expect(markup).toContain('data-variant="primary"');
    expect(markup).toContain('data-testid="status-primary"');
    expect(markup).toContain('data-variant="ghost"');
    expect(markup).toContain('data-testid="status-secondary"');
    expect(markup).toContain('data-testid="status-details-toggle"');
    expect(markup).toContain('class="gp-chip"');
    expect(markup.match(/class="gp-icon-btn"/g)).toHaveLength(3);
    const { body } = render(StatusPopover, { props: { snapshot: statusFixture("empty"), onaction: () => {} } });
    expect(body).toContain('data-variant="primary"');
    expect(body).toContain('data-variant="ghost"');
  });
});

describe("reduced transparency in the status popover", () => {
  // WKWebView does not implement prefers-reduced-transparency, so the media
  // query alone never fires for the macOS setting. The attribute selector is
  // what the native bridge reaches; the two must say the same thing.
  const styles = source.slice(source.indexOf("<style>")).replace(/\/\*[\s\S]*?\*\//g, "");
  const normalize = (text: string) => text.replace(/\s+/g, " ").trim();

  function mediaBody(): string {
    const start = styles.indexOf("@media (prefers-reduced-transparency: reduce)");
    expect(start).toBeGreaterThan(-1);
    const open = styles.indexOf("{", start);
    let depth = 0;
    for (let i = open; i < styles.length; i += 1) {
      if (styles[i] === "{") depth += 1;
      if (styles[i] === "}" && --depth === 0) return styles.slice(open + 1, i);
    }
    throw new Error("unterminated reduced-transparency block");
  }

  it("keeps the media query beside the attribute", () => {
    expect(styles).toContain("@media (prefers-reduced-transparency: reduce), (prefers-contrast: more), (forced-colors: active)");
  });

  it("restyles under html[data-transparency=reduced] with the media block's declarations", () => {
    const attribute = [...styles.matchAll(/:global\(html\[data-transparency="reduced"\]\)\s*([^{}]+)\{([^}]*)\}/g)]
      .map(([, selector, body]) => [normalize(selector), normalize(body)]);
    const media = [...mediaBody().matchAll(/([^{}]+)\{([^}]*)\}/g)]
      .map(([, selector, body]) => [normalize(selector), normalize(body)]);
    expect(media).toHaveLength(3);
    // The shell and the panel. The media block's third rule (inner cards) is
    // already satisfied by the glass rule through --surface and --line, and
    // repeating it would only add scoped widget-dialect selectors (rule 12).
    expect(attribute).toEqual(media.slice(0, 2));
    const [, , cards] = media;
    expect(cards[1]).toBe("background:var(--surface); border-color:var(--line);");
    expect(styles).toMatch(/--line:var\(--glass-edge\)/);
  });

  it("does not react to the unknown state", () => {
    expect(styles).not.toContain('data-transparency="unknown"');
  });
});

describe("status popover logo and agent requests overhaul", () => {
  it("replaces legacy Activity icons with the current Waylode Logo badge", () => {
    expect(source).toContain('import Logo from "../components/Logo.svelte"');
    expect(source).toContain("<Logo ");
    expect(source).not.toContain("Activity");
    const { body } = render(StatusPopover, { props: { snapshot: statusFixture("changes"), onaction: () => {} } });
    expect(body).toContain('aria-label="Waylode"');
    const empty = render(StatusPopover, { props: { snapshot: null, onaction: () => {} } }).body;
    expect(empty).toContain('aria-label="Waylode"');
  });

  it("renders waiting agent requests above the fold with blocking vs error distinction and overflow link", () => {
    const { body } = render(StatusPopover, { props: { snapshot: statusFixture("agents waiting"), onaction: () => {} } });
    const reqIdx = body.indexOf('data-testid="status-agent-requests"');
    const metricsIdx = body.indexOf('aria-label="Working tree counts"');
    expect(reqIdx).toBeGreaterThan(-1);
    expect(metricsIdx).toBeGreaterThan(reqIdx);
    expect(body).toContain("5 waiting for action");
    expect(body).toContain('data-urgency="blocking"');
    expect(body).toContain('data-urgency="error"');
    expect(body).toContain('data-tone="warn"');
    expect(body).toContain('data-tone="danger"');
    expect(body).toContain('data-launcher-icon="claude"');
    expect(body).toContain('data-launcher-icon="agy"');
    expect(body).toContain('data-launcher-icon="codex"');
    expect(body).toContain("Allow git push to origin/main");
    expect(body).toContain("<time");
    expect(body).toContain("+2 more in Agents");
    expect(body).not.toContain('data-testid="status-agent-quiet"');
  });

  it("renders the quiet agent strip when running or informational notices exist with zero waiting", () => {
    const { body } = render(StatusPopover, { props: { snapshot: statusFixture("agents quiet"), onaction: () => {} } });
    expect(body).not.toContain('data-testid="status-agent-requests"');
    expect(body).toContain('data-testid="status-agent-quiet"');
    expect(body).toContain("1 notice");
    expect(body).toContain("2 running · none waiting");
    expect(body).toContain('data-tone="info"');
  });

  it("surfaces waiting agent requests even when no repository is open", () => {
    const { body } = render(StatusPopover, { props: { snapshot: statusFixture("agents empty"), onaction: () => {} } });
    expect(body).toContain('data-testid="status-agent-requests"');
    expect(body).toContain("Claude Code");
    expect(body).toContain("Open repository");
    expect(body).not.toContain('aria-label="Working tree counts"');
  });

  it("renders <time> safely without throwing RangeError when atMs exceeds Date bounds", () => {
    const base = statusFixture("agents waiting");
    const snapshot = {
      ...base,
      agentRequests: [
        {
          ...base.agentRequests[0],
          id: "term:huge-at",
          atMs: 8_700_000_000_000_000,
        },
      ],
    };
    const { body } = render(StatusPopover, { props: { snapshot, onaction: () => {} } });
    expect(body).toContain("<time");
    expect(body).not.toContain('datetime="');
  });

  it("never renders 'none waiting' or 'No actions waiting' when agentsWaiting > 0 and agentRequests was stripped by repair", () => {
    const base = statusFixture("agents waiting");
    const broken = {
      ...base,
      agentsWaiting: 2,
      agentRequests: [
        {
          id: "\u0000",
          source: "terminal" as const,
          provider: "claude" as const,
          agentLabel: "Claude",
          repoLabel: "a",
          repoPath: "/r/a",
          urgency: "blocking" as const,
          reason: "Waiting",
          detail: null,
          atMs: 1000,
        },
      ],
      agentRequestsHidden: 0,
      agentsRunning: 1,
      agentsInformational: 1,
    };
    const { state } = sendableMenuState(broken);
    const { body } = render(StatusPopover, { props: { snapshot: state, onaction: () => {} } });
    expect(body).not.toContain("none waiting");
    expect(body).not.toContain("No actions waiting");
    expect(body).toContain('data-testid="status-agent-requests"');
    expect(body).toContain('data-testid="status-agent-fallback"');
    expect(body).toContain("2 waiting for action");
  });

  it("renders request rows cleanly when optional repoLabel, atMs, and detail are absent", () => {
    const base = statusFixture("agents waiting");
    const snapshot = {
      ...base,
      agentsWaiting: 1,
      agentRequestsHidden: 0,
      agentRequests: [
        {
          ...base.agentRequests[0],
          id: "term:minimal",
          repoLabel: "",
          repoPath: null,
          atMs: null,
          detail: null,
        },
      ],
    };
    const { body } = render(StatusPopover, { props: { snapshot, onaction: () => {} } });
    expect(body).toContain('data-request-id="term:minimal"');
    expect(body).not.toContain('class="request-age"');
    expect(body).not.toContain('class="request-detail"');
  });
});

describe("status popover Keep Awake card", () => {
  it("never calls cmd_awake_* directly and uses awake:* status actions", () => {
    expect(source).not.toContain("cmd_awake_");
    for (const action of [
      "awake:start:1800",
      "awake:start:3600",
      "awake:start:7200",
      "awake:start:14400",
      "awake:start-auto",
      "awake:extend:1800",
      "awake:end",
      "awake:open-settings",
    ]) {
      expect(source).toContain(action);
    }
  });

  it("hides the Keep Awake card when awake is absent or unsupported", () => {
    const absent = render(StatusPopover, {
      props: { snapshot: statusFixture("changes"), onaction: () => {} },
    }).body;
    expect(absent).not.toContain('data-testid="status-awake-card"');

    const unsupported = render(StatusPopover, {
      props: {
        snapshot: {
          ...statusFixture("changes"),
          awake: {
            supported: false,
            active: false,
            tier: "unprivilegedAssertion",
            mode: null,
            remainingSecs: null,
            expiresAtUnixMs: null,
            screenAwake: false,
            lidClosedArmed: false,
            batteryPct: null,
            thermalState: null,
            warning: null,
            trayCountdown: null,
          },
        },
        onaction: () => {},
      },
    }).body;
    expect(unsupported).not.toContain('data-testid="status-awake-card"');
  });

  it("renders quick-start durations when inactive and extend/end controls when active on macOS", () => {
    const inactive = render(StatusPopover, {
      props: {
        snapshot: {
          ...statusFixture("changes"),
          awake: {
            supported: true,
            active: false,
            tier: "lidClosedPmset",
            mode: null,
            remainingSecs: null,
            expiresAtUnixMs: null,
            screenAwake: false,
            lidClosedArmed: true,
            batteryPct: 82,
            thermalState: "nominal",
            warning: null,
            trayCountdown: null,
          },
        },
        onaction: () => {},
      },
    }).body;
    expect(inactive).toContain('data-testid="status-awake-card"');
    expect(inactive).toContain("Lid-closed ready");
    expect(inactive).toContain('data-testid="awake-start-1800"');
    expect(inactive).toContain('data-testid="awake-start-3600"');
    expect(inactive).toContain('data-testid="awake-start-7200"');
    expect(inactive).toContain('data-testid="awake-start-14400"');
    expect(inactive).toContain('data-testid="awake-start-auto"');
    expect(inactive).toContain('data-testid="awake-open-settings"');

    const active = render(StatusPopover, {
      props: {
        snapshot: {
          ...statusFixture("changes"),
          awake: {
            supported: true,
            active: true,
            tier: "lidClosedPmset",
            mode: { kind: "timed" },
            remainingSecs: 2700,
            expiresAtUnixMs: Date.now() + 2_700_000,
            screenAwake: false,
            lidClosedArmed: true,
            batteryPct: 65,
            thermalState: "fair",
            warning: "Thermal state fair",
            trayCountdown: "45m",
          },
        },
        onaction: () => {},
      },
    }).body;
    expect(active).toContain('data-testid="status-awake-card"');
    expect(active).toContain("45m");
    expect(active).toContain("Lid-closed armed");
    expect(active).toContain("65%");
    expect(active).toContain("Thermal state fair");
    expect(active).toContain('data-testid="awake-extend-1800"');
    expect(active).toContain('data-testid="awake-end"');
  });
});
