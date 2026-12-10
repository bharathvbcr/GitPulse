import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import HostLoadSetting from "./HostLoadSetting.svelte";
import {
  DEFAULT_HOST_LOAD_SETTINGS,
  type HostLoadSettings,
  resetHostLoadForTests,
  saveHostLoadSettings,
} from "../stores/hostLoadStore";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("../platform", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../platform")>();
  return { ...actual, isTauri: () => false };
});

afterEach(() => resetHostLoadForTests());

function supervisorBlock(body: string): string {
  const start = body.indexOf('data-testid="host-load-supervisor"');
  expect(start).toBeGreaterThan(-1);
  return body.slice(start, body.indexOf('data-testid="host-load-lease-settings"'));
}

describe("the memory supervisor setting", () => {
  it("names the three choices in plain words", () => {
    const block = supervisorBlock(render(HostLoadSetting).body);
    for (const word of ["When memory runs out", "Act", "Advise", "Off"]) {
      expect(block).toContain(word);
    }
    expect(block).toContain("pause the heaviest build or test under an agent");
    expect(block).toContain("only tell me what it would pause");
  });

  it("shows the default, act, as pressed before the backend has answered", () => {
    const block = supervisorBlock(render(HostLoadSetting).body);
    expect(block).not.toContain("no memory supervisor to switch");
    expect(block).toMatch(/aria-pressed="true"[^>]*data-active="true"[^>]*title="Pause the heaviest build or test under an agent"/);
  });

  it("offers ending a build at the cap as an opt-in that is off by default and shows what was saved", async () => {
    const label = "When a paused build is still paused after 10 minutes, end it instead of resuming it";
    const off = supervisorBlock(render(HostLoadSetting).body);
    expect(off).toContain(label);
    expect(off).toMatch(/role="switch"[^>]*aria-checked="false"/);
    const reported: HostLoadSettings = { ...DEFAULT_HOST_LOAD_SETTINGS, supervisor_terminate: true };
    await saveHostLoadSettings(reported);
    const on = supervisorBlock(render(HostLoadSetting).body);
    expect(on).toMatch(/role="switch"[^>]*aria-checked="true"/);
  });

  it("shows the reported mode as pressed", async () => {
    const reported: HostLoadSettings = { ...DEFAULT_HOST_LOAD_SETTINGS, supervisor: "advise" };
    await saveHostLoadSettings(reported);
    const block = supervisorBlock(render(HostLoadSetting).body);
    expect(block).not.toContain("no memory supervisor to switch");
    expect(block).toMatch(/aria-pressed="true"[^>]*data-active="true"[^>]*title="Only say what it would pause"/);
  });
});

function launchPolicyBlock(body: string): string {
  const start = body.indexOf('data-testid="host-load-launch-policy"');
  expect(start).toBeGreaterThan(-1);
  return body.slice(start, body.indexOf('data-testid="host-load-profile"'));
}

describe("the launch policy setting", () => {
  it("renders the three launch policy modes (Queue, Refuse, Off) and defaults to Refuse", () => {
    const block = launchPolicyBlock(render(HostLoadSetting).body);
    for (const label of ["Launch policy", "Queue", "Refuse", "Off"]) {
      expect(block).toContain(label);
    }
    expect(block).toMatch(/aria-pressed="true"[^>]*data-active="true"[^>]*title="Refuse agent launches under severe load until pressure clears"/);
  });

  it("marks Queue as pressed when launch_policy is queue", async () => {
    await saveHostLoadSettings({ ...DEFAULT_HOST_LOAD_SETTINGS, launch_policy: "queue", govern_launches: true });
    const block = launchPolicyBlock(render(HostLoadSetting).body);
    expect(block).toMatch(/aria-pressed="true"[^>]*data-active="true"[^>]*title="Queue launches in FIFO order under load and start them automatically once pressure clears"/);
  });
});
