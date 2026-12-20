// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * How far a harness page got, told to the runner while it runs.
 *
 * A page killed at its deadline sends no verdict, so the runner could say only
 * "did not finish" and the last file Vite served, which names a module the page
 * imported early, not where the time went. The runner (scripts/browser-regressions.mjs)
 * listens on `/__gp_progress/<id>`; each beat says how many checks have been
 * recorded and the last one's name, and the runner puts the newest beat in the
 * timeout message and the first and last beat's times in a passing page's
 * timing line.
 *
 * Beats are at most one per `BEAT_MS` (the newest wins, flushed by a timer), so a
 * 500-check page does not make 500 requests. Nothing here can fail a page: a
 * missing report parameter (a page opened by hand) or a refused request is
 * ignored.
 */
const BEAT_MS = 1000;

let pending: { count: number; name: string } | null = null;
let timer: ReturnType<typeof setTimeout> | undefined;

function progressUrl(): string | null {
  const report = new URL(location.href).searchParams.get("report");
  if (!report?.startsWith("/__gp_result/")) return null;
  return report.replace("/__gp_result/", "/__gp_progress/");
}

function flush(): Promise<void> {
  timer = undefined;
  const beat = pending;
  const url = progressUrl();
  pending = null;
  if (!beat || !url) return Promise.resolve();
  try {
    return fetch(url, { method: "POST", body: JSON.stringify(beat), keepalive: true }).then(() => undefined, () => undefined);
  } catch {
    // Progress is advisory; the verdict is what counts.
    return Promise.resolve();
  }
}

/** Sends the newest beat now, so the last beat a runner holds is the page's last check, not one up to `BEAT_MS` earlier. */
export function flushProgress(): Promise<void> {
  if (timer !== undefined) clearTimeout(timer);
  return flush();
}

/** Records that the page has now recorded `count` checks, the last named `name`. */
export function reportProgress(count: number, name: string): void {
  pending = { count, name: name.slice(0, 200) };
  if (timer === undefined) timer = setTimeout(() => void flush(), BEAT_MS);
}
