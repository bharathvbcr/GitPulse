import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import { get, writable } from "svelte/store";
import GovernanceStrictBanner from "./GovernanceStrictBanner.svelte";
import { harnessStore, type GovernanceSummary } from "../stores/harnessStore";
import { interfaceStore } from "../stores/interfaceStore";

const appSource = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "../../App.svelte"),
  "utf8",
);

function makeSummary(overrides: Partial<GovernanceSummary> = {}): GovernanceSummary {
  return {
    posture_tier: "strict",
    serve_posture: "devcouncil",
    strict_run: true,
    non_strict_reasons: [],
    weakened_flags: [],
    degraded_checks: [],
    active_grant_count: 0,
    ...overrides,
  };
}

afterEach(() => {
  vi.restoreAllMocks();
  interfaceStore.reset();
});

describe("GovernanceStrictBanner", () => {
  it("renders nothing (zero layout height) when strict_run is true or governance is absent", () => {
    const strictBody = render(GovernanceStrictBanner, {
      props: { governance: makeSummary({ strict_run: true }) },
    }).body;
    expect(strictBody).not.toContain('data-testid="governance-strict-banner"');
    expect(strictBody).not.toContain("not a strict run");

    const nullBody = render(GovernanceStrictBanner, {
      props: { governance: null },
    }).body;
    expect(nullBody).not.toContain('data-testid="governance-strict-banner"');
  });

  it("renders the exact non-strict warning, posture tier, grants, and degraded counts when strict_run is false", () => {
    const body = render(GovernanceStrictBanner, {
      props: {
        governance: makeSummary({
          posture_tier: "dev",
          serve_posture: "host",
          strict_run: false,
          non_strict_reasons: [
            "posture=dev",
            "weakened: harness.rules",
            "2 degraded checks",
            "1 active grant",
          ],
          weakened_flags: ["harness.rules"],
          degraded_checks: ["diff", "git"],
          active_grant_count: 1,
        }),
      },
    }).body;

    expect(body).toContain('data-testid="governance-strict-banner"');
    expect(body).toContain('data-posture-tier="dev"');
    expect(body).toContain('data-tone="warn"');
    expect(body).toContain("not a strict run:");
    expect(body).toContain(
      "posture=dev; weakened: harness.rules; 2 degraded checks; 1 active grant",
    );
    expect(body).toContain("1 granted");
    expect(body).toContain("2 degraded");
  });

  it("uses danger styling for yolo posture tier", () => {
    const body = render(GovernanceStrictBanner, {
      props: {
        governance: makeSummary({
          posture_tier: "yolo",
          serve_posture: "host",
          strict_run: false,
          non_strict_reasons: ["posture=yolo"],
        }),
      },
    }).body;

    expect(body).toContain('data-posture-tier="yolo"');
    expect(body).toContain('data-tone="danger"');
    expect(body).toContain("posture=yolo");
  });

  it("remains visible even when interfaceStore.showHarnessBadges is false", () => {
    interfaceStore.setShowHarnessBadges(false);
    const nonStrict = makeSummary({
      posture_tier: "dev",
      serve_posture: "host",
      strict_run: false,
      non_strict_reasons: ["posture=dev"],
    });
    const state = writable({
      ...get(harnessStore),
      governance: nonStrict,
    });
    vi.spyOn(harnessStore, "subscribe").mockImplementation(state.subscribe);

    const body = render(GovernanceStrictBanner).body;
    expect(body).toContain('data-testid="governance-strict-banner"');
    expect(body).toContain("not a strict run:");
    expect(body).toContain("posture=dev");

    // App.svelte mounts GovernanceStrictBanner outside showHarnessBadges and zenMode gates.
    expect(appSource).toContain("<GovernanceStrictBanner />");
    const strippedShowHarnessBlocks = appSource.replace(
      /\{#if \$interfaceStore\.showHarnessBadges[\s\S]*?\{\/if\}/g,
      "",
    );
    expect(strippedShowHarnessBlocks).toContain("<GovernanceStrictBanner />");
  });
});
