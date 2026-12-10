import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import {
  AGENT_SLOT_PROMOTED_EVENT,
  DEFAULT_HOST_LOAD_SETTINGS,
  DEFAULT_SESSIONS,
  SLOT_QUEUED_CODE,
  defaultAgentSlotsForTier,
} from "../../stores/hostLoadStore";

const read = (rel: string) => readFileSync(new URL(rel, import.meta.url), "utf8");

describe("Adaptive agent slot cap defaults and tier sizing", () => {
  it("defaults to Queue mode, profile-derived slot count, and opt-in auto-park OFF", () => {
    expect(DEFAULT_SESSIONS.mode).toBe("queue");
    expect(DEFAULT_SESSIONS.slots).toBeNull();
    expect(DEFAULT_SESSIONS.auto_park_idle).toBe(false);
    expect(DEFAULT_HOST_LOAD_SETTINGS.sessions).toEqual(DEFAULT_SESSIONS);
  });

  it("derives default agent slot budgets from the resource profile tier", () => {
    expect(defaultAgentSlotsForTier("compact")).toBe(2);
    expect(defaultAgentSlotsForTier("standard")).toBe(4);
    expect(defaultAgentSlotsForTier("roomy")).toBe(6);
    expect(defaultAgentSlotsForTier(null)).toBe(4);
    expect(defaultAgentSlotsForTier(undefined)).toBe(4);
  });

  it("exports stable IPC/event identifiers matching the Rust backend", () => {
    expect(SLOT_QUEUED_CODE).toBe("slot_queued");
    expect(AGENT_SLOT_PROMOTED_EVENT).toBe("agent-slot-promoted");
  });
});

describe("Agent slots UI contracts", () => {
  it("HostLoadSetting exposes Agent slots mode, profile-derived slot count, and opt-in auto-park toggle", () => {
    const src = read("../HostLoadSetting.svelte");
    expect(src).toContain('data-testid="host-load-agent-slots"');
    expect(src).toContain("Auto-park idle Waylode sessions when launches wait");
    expect(src).toContain("defaultAgentSlotsForTier");
    expect(src).toContain('value: "queue"');
    expect(src).toContain('value: "refuse"');
    expect(src).toContain('value: "off"');
  });

  it("HostLoadAgentSlots renders capacity bar, sessions table with Park, and FIFO waitlist with Cancel and Admit anyway", () => {
    const src = read("./HostLoadAgentSlots.svelte");
    expect(src).toContain('data-testid="host-load-agent-slots-card"');
    expect(src).toContain('data-testid="host-load-agent-slots-bar"');
    expect(src).toContain('data-testid="host-load-auto-park-toggle"');
    expect(src).toContain('data-testid="host-load-agent-slot-park"');
    expect(src).toContain('data-testid="host-load-waitlist"');
    expect(src).toContain('data-testid="host-load-waitlist-cancel"');
    expect(src).toContain('data-testid="host-load-waitlist-admit"');
    expect(src).toContain("admitWaitlistAnyway");
    expect(src).toContain("cancelAgentSlotWaitlist");
  });

  it("HostLoadSection mounts HostLoadAgentSlots above HostLoadLeases", () => {
    const src = read("./HostLoadSection.svelte");
    const slotsIdx = src.indexOf("<HostLoadAgentSlots />");
    const leasesIdx = src.indexOf("<HostLoadLeases />");
    expect(slotsIdx).toBeGreaterThan(-1);
    expect(leasesIdx).toBeGreaterThan(slotsIdx);
  });

  it("TaskHandoffForm displays slot usage, enqueues on slot_queued, and offers Park idle session, Cancel, and Admit anyway", () => {
    const src = read("../TaskHandoffForm.svelte");
    expect(src).toContain("SLOT_QUEUED_CODE");
    expect(src).toContain("enqueueAgentSlotWaitlist");
    expect(src).toContain("listenAgentSlotPromoted");
    expect(src).toContain('data-testid="handoff-slot-usage"');
    expect(src).toContain('data-testid="handoff-waitlist-notice"');
    expect(src).toContain('data-testid="handoff-park-idle"');
    expect(src).toContain('data-testid="handoff-waitlist-cancel"');
    expect(src).toContain('data-testid="handoff-waitlist-admit"');
  });
});
