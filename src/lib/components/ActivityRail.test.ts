import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import ActivityRail from "./ActivityRail.svelte";
import { interfaceStore } from "../stores/interfaceStore";

const renderRail = (settingsOpen = false) =>
  render(ActivityRail, {
    props: {
      settingsOpen,
      onSelectSurface: () => {},
      onToggleSettings: () => {},
    },
  }).body;

afterEach(() => {
  interfaceStore.setGlobalSurface("repository");
});

describe("ActivityRail", () => {
  it("renders all five workspace destinations at a compact 64px width", () => {
    const body = renderRail();
    expect(body).toContain('data-testid="activity-rail"');
    expect(body).toContain("w-16");

    const repos = body.indexOf('data-testid="activity-rail-repos"');
    const agents = body.indexOf('data-testid="activity-rail-agents"');
    const tasks = body.indexOf('data-testid="activity-rail-tasks"');
    const fleet = body.indexOf('data-testid="activity-rail-fleet"');
    const settings = body.indexOf('data-testid="activity-rail-settings"');

    expect(repos).toBeGreaterThan(-1);
    expect(agents).toBeGreaterThan(repos);
    expect(tasks).toBeGreaterThan(agents);
    expect(fleet).toBeGreaterThan(tasks);
    expect(settings).toBeGreaterThan(fleet);
  });

  it("marks the active global surface with aria-current=page", () => {
    interfaceStore.setGlobalSurface("agents");
    const body = renderRail(false);
    const agentsTag = /<button\b[^>]*data-testid="activity-rail-agents"[^>]*>/.exec(body)?.[0] ?? "";
    const reposTag = /<button\b[^>]*data-testid="activity-rail-repos"[^>]*>/.exec(body)?.[0] ?? "";
    expect(agentsTag).toContain('aria-current="page"');
    expect(reposTag).not.toContain('aria-current="page"');
  });

  it("moves aria-current=page onto Settings when Settings is open", () => {
    interfaceStore.setGlobalSurface("agents");
    const body = renderRail(true);
    const settingsTag = /<button\b[^>]*data-testid="activity-rail-settings"[^>]*>/.exec(body)?.[0] ?? "";
    const agentsTag = /<button\b[^>]*data-testid="activity-rail-agents"[^>]*>/.exec(body)?.[0] ?? "";
    expect(settingsTag).toContain('aria-current="page"');
    expect(agentsTag).not.toContain('aria-current="page"');
  });
});
