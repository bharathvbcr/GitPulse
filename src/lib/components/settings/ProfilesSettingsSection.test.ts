import { describe, expect, it, beforeEach } from "vitest";
import { render } from "svelte/server";
import ProfilesSettingsSection from "./ProfilesSettingsSection.svelte";
import WorkspaceLayoutPopover from "../WorkspaceLayoutPopover.svelte";
import { interfaceStore } from "../../stores/interfaceStore";

describe("ProfilesSettingsSection", () => {
  beforeEach(() => {
    interfaceStore.reset();
  });

  it("renders built-in presets with layout geometry pills and an empty Saved Profiles shelf", () => {
    const { body } = render(ProfilesSettingsSection, { props: { part: "presets" } });
    expect(body).toContain("Full Agentic");
    expect(body).toContain("Pure Git");
    expect(body).toContain("Minimal");
    expect(body).toContain('data-testid="saved-profiles-shelf"');
    expect(body).toContain("No saved profiles yet.");
  });

  it("renders saved profiles with geometry preview pills and apply/pin/delete actions", () => {
    const saved = {
      id: "profile-review-workspace",
      name: "Review Workspace",
      updatedAt: "2026-01-01T00:00:00.000Z",
      payload: {
        sidebarSide: "right",
        terminalDockPosition: "right",
        density: "compact",
        diffLayout: "split",
        panelModes: { sidebar: "overlay", dock: "docked" },
        statusBarMode: "compact",
      },
    };
    interfaceStore.saveProfile(saved);

    try {
      const { body } = render(ProfilesSettingsSection, { props: { part: "presets" } });
      expect(body).toContain("Review Workspace");
      expect(body).toContain("Sidebar right");
      expect(body).toContain("Split diff");
      expect(body).toContain("Compact");
      expect(body).toContain("Apply globally");
      expect(body).toContain("Delete");
    } finally {
      interfaceStore.deleteProfile(saved.id);
    }
  });
});

describe("WorkspaceLayoutPopover", () => {
  beforeEach(() => {
    interfaceStore.reset();
  });

  it("renders Agent Focus toggle, Pin to repository control, presets, and saved profiles when open", async () => {
    const { repoStore } = await import("../../stores/repoStore");
    await repoStore.openRepo("/repo/layout-popover-test", { allowBroken: true, activate: true });
    const saved = {
      id: "profile-pairing-layout",
      name: "Pairing Layout",
      updatedAt: "2026-01-01T00:00:00.000Z",
      payload: {
        sidebarSide: "left",
        density: "spacious",
        diffLayout: "split",
      },
    };
    interfaceStore.saveProfile(saved);

    try {
      const { body } = render(WorkspaceLayoutPopover, {
        props: { open: true, anchor: null, onClose: () => {} },
      });
      expect(body).toContain('data-testid="workspace-layout-popover"');
      expect(body).toContain('data-testid="agent-focus-toggle"');
      expect(body).toContain('data-testid="layout-pin-repo-toggle"');
      expect(body).toContain("Full Agentic");
      expect(body).toContain("Pure Git");
      expect(body).toContain("Minimal");
      expect(body).toContain("Pairing Layout");
    } finally {
      interfaceStore.deleteProfile(saved.id);
      await repoStore.closeActiveTab();
    }
  });
});
