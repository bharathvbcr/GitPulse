/**
 * Client-side helpers for the unified Mavi harness registry.
 *
 * Host capabilities returned by `cmd_mavi_harnesses` are the single source of
 * truth for SSH gating, live mode switching, terminal handoff, model catalog
 * refresh, and Antigravity native ACP vs terminal fallback behavior.
 */
import type { LauncherKind } from "../terminal/tabs";
import type { HarnessCapabilities, HarnessDescriptor, MaviBackend } from "./types";

export const DEFAULT_HARNESS_ID = "claude";
export const CUSTOM_ACP_PREFIX = "acp:";

const BUILTIN_HARNESS_IDS = new Set(["claude", "codex", "agy"]);
const CUSTOM_ACP_ID_RE = /^acp:[a-z0-9][a-z0-9_-]{0,63}$/;

export const CLAUDE_CAPABILITIES: Readonly<HarnessCapabilities> = {
  supportsSsh: true,
  supportsLiveModeSwitch: true,
  supportsResume: true,
  supportsTerminalHandoff: true,
  supportsModelCatalog: true,
};

export const CODEX_CAPABILITIES: Readonly<HarnessCapabilities> = {
  supportsSsh: false,
  supportsLiveModeSwitch: false,
  supportsResume: true,
  supportsTerminalHandoff: false,
  supportsModelCatalog: false,
};

export const ANTIGRAVITY_CAPABILITIES: Readonly<HarnessCapabilities> = {
  supportsSsh: false,
  supportsLiveModeSwitch: false,
  supportsResume: false,
  supportsTerminalHandoff: false,
  supportsModelCatalog: true,
};

export const CUSTOM_ACP_CAPABILITIES: Readonly<HarnessCapabilities> = {
  supportsSsh: false,
  supportsLiveModeSwitch: false,
  supportsResume: false,
  supportsTerminalHandoff: false,
  supportsModelCatalog: false,
};

/**
 * Fallback descriptors used before `cmd_mavi_harnesses` responds or in
 * browser-only test environments.
 */
export const FALLBACK_HARNESSES: readonly HarnessDescriptor[] = [
  {
    id: "claude",
    label: "Claude Code",
    backend: "claude",
    launcherId: null,
    available: true,
    availabilityNote: null,
    terminalFallback: false,
    capabilities: CLAUDE_CAPABILITIES,
  },
  {
    id: "codex",
    label: "Codex",
    backend: "codex",
    launcherId: null,
    available: true,
    availabilityNote: null,
    terminalFallback: false,
    capabilities: CODEX_CAPABILITIES,
  },
  {
    id: "agy",
    label: "Antigravity",
    backend: "acp",
    launcherId: null,
    available: true,
    availabilityNote: null,
    terminalFallback: false,
    capabilities: ANTIGRAVITY_CAPABILITIES,
  },
];

/** Whether `value` is a valid built-in harness id or `acp:<slug>` custom harness id. */
export function isValidHarnessId(value: unknown): value is string {
  return typeof value === "string" && (BUILTIN_HARNESS_IDS.has(value) || CUSTOM_ACP_ID_RE.test(value));
}

/** Whether `value` is a valid `MaviBackend`. */
export function isMaviBackend(value: unknown): value is MaviBackend {
  return value === "claude" || value === "codex" || value === "acp";
}

/** Derives a safe `{ harnessId, backend, launcherId }` triple for a new or legacy record. */
export function resolveThreadHarnessMeta(input: {
  harnessId?: unknown;
  backend?: unknown;
  launcherId?: unknown;
}): { harnessId: string; backend: MaviBackend; launcherId: string | null } {
  const launcherId =
    typeof input.launcherId === "string" && input.launcherId.trim().length > 0
      ? input.launcherId.trim()
      : null;

  let backend: MaviBackend = isMaviBackend(input.backend) ? input.backend : "claude";
  let harnessId: string;

  if (isValidHarnessId(input.harnessId)) {
    harnessId = input.harnessId;
    if (!isMaviBackend(input.backend)) {
      backend = harnessId === "codex" ? "codex" : harnessId === "claude" ? "claude" : "acp";
    }
  } else if (backend === "codex") {
    harnessId = "codex";
  } else if (backend === "acp") {
    harnessId = launcherId ? `${CUSTOM_ACP_PREFIX}${launcherId}` : "agy";
  } else {
    harnessId = DEFAULT_HARNESS_ID;
  }

  const effectiveLauncherId =
    launcherId ??
    (harnessId.startsWith(CUSTOM_ACP_PREFIX) ? harnessId.slice(CUSTOM_ACP_PREFIX.length) : null);

  return { harnessId, backend, launcherId: effectiveLauncherId };
}

/** Finds a harness descriptor by id, falling back to Claude Code when absent. */
export function findHarness(
  harnessId: string | null | undefined,
  harnesses: readonly HarnessDescriptor[] = FALLBACK_HARNESSES,
): HarnessDescriptor {
  const list = harnesses.length > 0 ? harnesses : FALLBACK_HARNESSES;
  if (harnessId) {
    const match = list.find((h) => h.id === harnessId);
    if (match) return match;
  }
  return list.find((h) => h.id === DEFAULT_HARNESS_ID) ?? list[0]!;
}

/** Resolves the descriptor for a persisted or live `ThreadRecord`. */
export function harnessForRecord(
  record: { harnessId?: string; backend?: MaviBackend; launcherId?: string | null },
  harnesses: readonly HarnessDescriptor[] = FALLBACK_HARNESSES,
): HarnessDescriptor {
  const meta = resolveThreadHarnessMeta(record);
  const direct = harnesses.find((h) => h.id === meta.harnessId);
  if (direct) return direct;
  if (meta.launcherId) {
    const byLauncher = harnesses.find((h) => h.launcherId === meta.launcherId);
    if (byLauncher) return byLauncher;
    return {
      id: meta.harnessId,
      label: meta.launcherId,
      backend: "acp",
      launcherId: meta.launcherId,
      available: false,
      availabilityNote: `Custom ACP profile '${meta.launcherId}' is not currently configured.`,
      terminalFallback: false,
      capabilities: CUSTOM_ACP_CAPABILITIES,
    };
  }
  return findHarness(meta.harnessId, harnesses);
}

/** Short display badge label for compact surfaces such as the thread rail. */
export function harnessShortLabel(harness: Pick<HarnessDescriptor, "id" | "label">): string {
  if (harness.id === "claude") return "Claude";
  return harness.label;
}

/** Built-in `LauncherIcon` kind when one exists, or `null` for custom ACP harnesses. */
export function harnessIconKind(harnessId: string): LauncherKind | null {
  if (harnessId === "claude" || harnessId === "codex" || harnessId === "agy") {
    return harnessId;
  }
  return null;
}

/** Model catalog launcher key when `supportsModelCatalog` is true, else `null`. */
export function modelCatalogLauncherFor(harness: HarnessDescriptor): LauncherKind | null {
  if (!harness.capabilities.supportsModelCatalog) return null;
  if (harness.id === "claude" || harness.id === "agy" || harness.id === "codex") {
    return harness.id;
  }
  return null;
}

/** Compact capability tags rendered in the left column of the Harness & Model drawer. */
export function harnessCapabilityTags(harness: HarnessDescriptor): string[] {
  if (!harness.available) return ["Unavailable"];
  const tags: string[] = ["Local"];
  if (harness.capabilities.supportsSsh) tags.push("SSH");
  if (harness.terminalFallback) {
    tags.push("Terminal fallback");
  } else if (harness.backend === "acp") {
    tags.push("ACP");
  }
  return tags;
}

/** Muted capability summary rendered in the footer of the Harness & Model drawer. */
export function harnessCapabilitySummary(harness: HarnessDescriptor): string {
  if (!harness.available) {
    return harness.availabilityNote ?? `${harness.label} is not installed on PATH.`;
  }
  if (harness.terminalFallback) {
    return (
      harness.availabilityNote ??
      "Terminal fallback · Launches in the terminal dock · Local worktree only"
    );
  }
  const parts: string[] = [];
  if (harness.backend === "acp") parts.push("Native ACP chat");
  else if (harness.backend === "codex") parts.push("Native Codex chat");
  else parts.push("Native structured chat");

  parts.push(harness.capabilities.supportsSsh ? "Local & SSH" : "Local worktree only");

  if (!harness.capabilities.supportsLiveModeSwitch) {
    parts.push("Live mode switch unavailable");
  }
  return parts.join(" · ");
}

/** Whether a rail search token list matches a thread's title, target, status, or harness. */
export function matchesThreadFilter(
  query: string,
  fields: { title: string; targetLabel: string; statusLabel: string; harness: Pick<HarnessDescriptor, "id" | "label" | "backend"> },
): boolean {
  const tokens = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (tokens.length === 0) return true;
  const haystack = [
    fields.title,
    fields.targetLabel,
    fields.statusLabel,
    fields.harness.label,
    fields.harness.id,
    fields.harness.backend,
  ]
    .join(" ")
    .toLowerCase();
  return tokens.every((token) => haystack.includes(token));
}
