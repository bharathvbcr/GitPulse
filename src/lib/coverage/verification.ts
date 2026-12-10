import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../ipc/invoke";
import type {
  CoverageArtifactChangedPayload,
  CoverageVerificationHistory,
  CoverageVerificationRun,
} from "./types";

export const COVERAGE_ARTIFACT_CHANGED_EVENT = "coverage-artifact-changed";

export async function startCoverageWatch(repoPath: string): Promise<void> {
  await invoke<void>("cmd_start_coverage_watch", { repoPath });
}

export async function stopCoverageWatch(repoPath: string): Promise<void> {
  await invoke<void>("cmd_stop_coverage_watch", { repoPath });
}

export async function getCoverageVerificationHistory(
  repoPath: string,
): Promise<CoverageVerificationHistory> {
  return invoke<CoverageVerificationHistory>("cmd_get_coverage_verification_history", { repoPath });
}

export async function recordCoverageVerification(
  repoPath: string,
  trigger: string,
  options?: {
    sessionId?: string | null;
    sessionLauncher?: string | null;
    sessionStatus?: string | null;
  },
): Promise<CoverageVerificationHistory> {
  return invoke<CoverageVerificationHistory>("cmd_record_coverage_verification", {
    repoPath,
    trigger,
    sessionId: options?.sessionId ?? null,
    sessionLauncher: options?.sessionLauncher ?? null,
    sessionStatus: options?.sessionStatus ?? null,
  });
}

export async function notifyCoverageSession(
  repoPath: string,
  sessionId: string,
  status: string,
  launcher?: string | null,
): Promise<CoverageVerificationHistory> {
  return invoke<CoverageVerificationHistory>("cmd_notify_coverage_session", {
    repoPath,
    sessionId,
    launcher: launcher ?? null,
    status,
  });
}

export async function listenCoverageArtifactChanged(
  handler: (payload: CoverageArtifactChangedPayload) => void,
): Promise<UnlistenFn> {
  return listen<CoverageArtifactChangedPayload>(COVERAGE_ARTIFACT_CHANGED_EVENT, (event) => {
    if (event.payload) handler(event.payload);
  });
}

export function formatSignedPercentDelta(delta: number): string {
  if (!Number.isFinite(delta) || delta === 0) return "0.0%";
  const sign = delta > 0 ? "+" : "";
  return `${sign}${delta.toFixed(1)}%`;
}

export function formatSignedLineDelta(delta: number): string {
  if (!Number.isFinite(delta) || delta === 0) return "0 lines";
  const sign = delta > 0 ? "+" : "";
  const unit = Math.abs(delta) === 1 ? "line" : "lines";
  return `${sign}${delta} ${unit}`;
}

export function formatVerificationTrigger(trigger: string): string {
  switch (trigger) {
    case "artifact_changed":
      return "Artifact updated";
    case "session_exited":
      return "Session exited";
    case "session_started":
      return "Session started";
    case "manual_rescan":
      return "Manual rescan";
    default:
      return trigger || "Verification";
  }
}

export function formatVerificationDeltaSummary(run: CoverageVerificationRun | null | undefined): string | null {
  if (!run) return null;
  const overall = `${run.overall.percentage.toFixed(1)}% (${run.overall.lines_hit}/${run.overall.lines_found} lines)`;
  if (!run.delta) {
    return `Latest verification (${formatVerificationTrigger(run.trigger)}): ${overall} (baseline snapshot).`;
  }
  const d = run.delta;
  const headline =
    `Latest verification (${formatVerificationTrigger(run.trigger)}): ${overall}, ` +
    `delta ${formatSignedPercentDelta(d.overall_percentage_delta)} (${formatSignedLineDelta(d.overall_lines_hit_delta)}).`;
  if (d.files.length === 0) {
    return `${headline} No file coverage deltas recorded since the previous run.`;
  }
  const topFiles = d.files.slice(0, 8).map(
    (f) =>
      `- ${f.path} (${f.status}): ${f.previous_percentage.toFixed(1)}% -> ${f.current_percentage.toFixed(1)}% (${formatSignedPercentDelta(f.percentage_delta)}, ${formatSignedLineDelta(f.lines_hit_delta)})`,
  );
  const more =
    d.total_changed_files > topFiles.length
      ? [`- …and ${d.total_changed_files - topFiles.length} more changed files.`]
      : [];
  return [headline, "Changed files:", ...topFiles, ...more].join("\n");
}
