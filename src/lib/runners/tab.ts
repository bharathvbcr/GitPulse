/**
 * Client-side PTY marks associating a local terminal PTY id with its remote
 * runner label and optional remote session id (`sess-...`) across webview
 * reloads.
 */

interface RunnerPtyMark {
  label: string;
  sessionId?: string;
}

const MARK_KEY = "gitpulse.runnerTabs.v1";
const MAX_MARKS = 64;
const marks = new Map<string, RunnerPtyMark>();
let loaded = false;

function load(): void {
  if (loaded) return;
  loaded = true;
  try {
    const raw: unknown = JSON.parse(globalThis.sessionStorage?.getItem(MARK_KEY) ?? "{}");
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return;
    for (const [id, entry] of Object.entries(raw)) {
      if (marks.size >= MAX_MARKS) break;
      if (typeof entry === "string") {
        marks.set(id, { label: entry });
      } else if (entry && typeof entry === "object" && !Array.isArray(entry)) {
        const record = entry as Record<string, unknown>;
        if (typeof record.label === "string") {
          const sessionId =
            typeof record.sessionId === "string" && record.sessionId ? record.sessionId : undefined;
          marks.set(id, sessionId ? { label: record.label, sessionId } : { label: record.label });
        }
      }
    }
  } catch {
    /* storage unavailable or unreadable */
  }
}

function save(): void {
  try {
    globalThis.sessionStorage?.setItem(MARK_KEY, JSON.stringify(Object.fromEntries(marks)));
  } catch {
    /* storage unavailable */
  }
}

export function markRunnerPty(ptyId: string, label: string, sessionId?: string | null): void {
  load();
  const prev = marks.get(ptyId);
  const resolvedSessionId =
    typeof sessionId === "string" && sessionId.trim() ? sessionId.trim() : prev?.sessionId;
  marks.delete(ptyId);
  marks.set(ptyId, resolvedSessionId ? { label, sessionId: resolvedSessionId } : { label });
  while (marks.size > MAX_MARKS) {
    const oldest = marks.keys().next();
    if (oldest.done) break;
    marks.delete(oldest.value);
  }
  save();
}

export function runnerLabelOfPty(ptyId: string | null | undefined): string | null {
  if (!ptyId) return null;
  load();
  return marks.get(ptyId)?.label ?? null;
}

export function runnerSessionIdOfPty(ptyId: string | null | undefined): string | null {
  if (!ptyId) return null;
  load();
  return marks.get(ptyId)?.sessionId ?? null;
}
