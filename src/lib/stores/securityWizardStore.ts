import { get, writable, type Readable } from "svelte/store";

export const SECURITY_WIZARD_STORAGE_KEY = "waylode.security-wizard.v1";

export const SECURITY_WIZARD_STEPS = [
  "trust",
  "posture",
  "egress",
  "manvi",
  "org",
] as const;

export type SecurityWizardStep = (typeof SECURITY_WIZARD_STEPS)[number];

export interface SecurityWizardStepMeta {
  readonly id: SecurityWizardStep;
  readonly number: number;
  readonly shortLabel: string;
  readonly title: string;
  readonly summary: string;
  readonly optional?: boolean;
}

export const SECURITY_WIZARD_STEP_META: readonly SecurityWizardStepMeta[] = [
  {
    id: "trust",
    number: 1,
    shortLabel: "Trust",
    title: "Repository & folder trust",
    summary: "Decide which code directories may run Git hooks, scripts, agents, and terminals.",
  },
  {
    id: "posture",
    number: 2,
    shortLabel: "Isolation",
    title: "Runtime isolation posture",
    summary: "Choose Contained (default), Container, or Native with live backend probing.",
  },
  {
    id: "egress",
    number: 3,
    shortLabel: "Egress",
    title: "Outbound network rules",
    summary: "Control which external domains contained and containerized sessions may reach.",
  },
  {
    id: "manvi",
    number: 4,
    shortLabel: "Manvi Gate",
    title: "Manvi policy gate routing",
    summary: "Route managed agent runs and Mavi sessions through Waylode's containment and policy checks.",
  },
  {
    id: "org",
    number: 5,
    shortLabel: "Org Floor",
    title: "Optional organization SSO & Ed25519 floor",
    summary: "Optionally pin an organization OIDC issuer or signed Ed25519 posture floor. Skip anytime — Waylode is local-first with zero sign-in.",
    optional: true,
  },
];

export interface SecurityWizardPersistedState {
  step: SecurityWizardStep;
  completedSteps: SecurityWizardStep[];
  skippedOrg: boolean;
  completedAt: string | null;
}

export interface SecurityWizardState extends SecurityWizardPersistedState {
  open: boolean;
}

const DEFAULT_PERSISTED: SecurityWizardPersistedState = {
  step: "trust",
  completedSteps: [],
  skippedOrg: false,
  completedAt: null,
};

function isStep(value: unknown): value is SecurityWizardStep {
  return (
    typeof value === "string" &&
    (SECURITY_WIZARD_STEPS as readonly string[]).includes(value)
  );
}

function readPersisted(): SecurityWizardPersistedState {
  if (typeof window === "undefined" || typeof window.localStorage === "undefined") {
    return { ...DEFAULT_PERSISTED, completedSteps: [] };
  }
  try {
    const raw = window.localStorage.getItem(SECURITY_WIZARD_STORAGE_KEY);
    if (!raw) return { ...DEFAULT_PERSISTED, completedSteps: [] };
    const parsed = JSON.parse(raw) as Partial<SecurityWizardPersistedState>;
    const step = isStep(parsed.step) ? parsed.step : "trust";
    const completedSteps = Array.isArray(parsed.completedSteps)
      ? parsed.completedSteps.filter(isStep)
      : [];
    return {
      step,
      completedSteps: Array.from(new Set(completedSteps)),
      skippedOrg: Boolean(parsed.skippedOrg),
      completedAt: typeof parsed.completedAt === "string" ? parsed.completedAt : null,
    };
  } catch {
    return { ...DEFAULT_PERSISTED, completedSteps: [] };
  }
}

function writePersisted(state: SecurityWizardPersistedState): void {
  if (typeof window === "undefined" || typeof window.localStorage === "undefined") {
    return;
  }
  try {
    window.localStorage.setItem(
      SECURITY_WIZARD_STORAGE_KEY,
      JSON.stringify({
        step: state.step,
        completedSteps: state.completedSteps,
        skippedOrg: state.skippedOrg,
        completedAt: state.completedAt,
      }),
    );
  } catch {
    // Ignore storage quota or private-mode failures.
  }
}

function initialState(): SecurityWizardState {
  return {
    open: false,
    ...readPersisted(),
  };
}

const store = writable<SecurityWizardState>(initialState());

export const securityWizardStore: Readable<SecurityWizardState> = {
  subscribe: store.subscribe,
};

function updateAndPersist(
  updater: (current: SecurityWizardState) => SecurityWizardState,
): void {
  store.update((current) => {
    const next = updater(current);
    writePersisted(next);
    return next;
  });
}

export function openSecurityWizard(step?: SecurityWizardStep): void {
  updateAndPersist((current) => ({
    ...current,
    open: true,
    step: step ?? current.step,
  }));
}

export function closeSecurityWizard(): void {
  store.update((current) => ({ ...current, open: false }));
}

export function setSecurityWizardStep(step: SecurityWizardStep): void {
  updateAndPersist((current) => ({ ...current, step }));
}

export function markSecurityStepDone(step: SecurityWizardStep): void {
  updateAndPersist((current) => ({
    ...current,
    completedSteps: current.completedSteps.includes(step)
      ? current.completedSteps
      : [...current.completedSteps, step],
  }));
}

export function advanceSecurityWizardStep(): void {
  const current = get(store);
  const idx = SECURITY_WIZARD_STEPS.indexOf(current.step);
  markSecurityStepDone(current.step);
  if (idx >= 0 && idx < SECURITY_WIZARD_STEPS.length - 1) {
    setSecurityWizardStep(SECURITY_WIZARD_STEPS[idx + 1]);
  }
}

export function previousSecurityWizardStep(): void {
  const current = get(store);
  const idx = SECURITY_WIZARD_STEPS.indexOf(current.step);
  if (idx > 0) {
    setSecurityWizardStep(SECURITY_WIZARD_STEPS[idx - 1]);
  }
}

export function skipOrgStep(): void {
  updateAndPersist((current) => ({
    ...current,
    skippedOrg: true,
    completedSteps: current.completedSteps.includes("org")
      ? current.completedSteps
      : [...current.completedSteps, "org"],
    completedAt: new Date().toISOString(),
    open: false,
  }));
}

export function completeSecurityWizard(): void {
  updateAndPersist((current) => ({
    ...current,
    completedSteps: Array.from(new Set([...current.completedSteps, current.step])),
    completedAt: new Date().toISOString(),
    open: false,
  }));
}

export function resetSecurityWizard(): void {
  if (typeof window !== "undefined" && typeof window.localStorage !== "undefined") {
    try {
      window.localStorage.removeItem(SECURITY_WIZARD_STORAGE_KEY);
    } catch {
      // Ignore storage errors.
    }
  }
  store.set({
    open: false,
    ...DEFAULT_PERSISTED,
    completedSteps: [],
  });
}
