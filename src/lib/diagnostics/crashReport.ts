/**
 * Pure logic behind the crash dialog: what the report says, how it is trimmed
 * to fit a URL, and what may be posted.
 *
 * Everything here is local. The Rust side already redacted secrets before the
 * marker reached this module (see `src-tauri/src/logging/crash.rs`); this module
 * adds the home-directory scrub, strips what an issue cannot carry, and fits
 * the text to the two ways it can leave the machine — the browser URL and
 * `gh` — each only after an explicit click.
 */
import { REPOSITORY_URL } from "../updates/updateCheck";
import { redactDiagnosticText } from "./diagnostics";
import { scrubHomeDir } from "./logReport";

export type CrashKind = "panic" | "web_content" | "unclean_exit";

/** Mirrors `CrashMarker` in src-tauri/src/logging/crash.rs (serde snake_case). */
export interface CrashMarker {
  schema: number;
  kind: CrashKind;
  session_id: string;
  version: string;
  channel: string;
  build: string;
  os: string;
  arch: string;
  at_secs: number;
  message: string;
  location: string;
  backtrace: string[];
}

/** Mirrors `CrashReportView` in the same file. */
export interface CrashReportView {
  marker: CrashMarker;
  signature: string;
  home_dir: string;
  log_tail: string[];
  log_note: string | null;
}

/** The whole encoded issue URL stays under this, well inside what GitHub and browsers accept. */
export const MAX_ISSUE_URL_CHARS = 6000;
/** `gh issue create` title limit is 256 characters; the title is kept well under it. */
export const MAX_TITLE_CHARS = 120;
/** The posted body stays under the backend's 64 KiB limit. */
export const MAX_BODY_BYTES = 60 * 1024;
export const MAX_REPORT_LOG_LINES = 200;
export const MAX_REPORT_LOG_BYTES = 32 * 1024;

/** The marker that tells the reader a URL-borne copy of the report was cut. */
export const URL_TRUNCATION_NOTE =
  "\n\n[Truncated to fit a link. The full report was copied to your clipboard: paste it here.]";

/**
 * Invisible format characters (the bidi overrides, zero-width joiners and the
 * like). The backend refuses them in an issue, so the preview must not carry
 * them: what is shown is what is sent.
 */
const FORMAT_CHARS = /\p{Cf}/u;
// eslint-disable-next-line no-control-regex -- the point is to remove them
const BODY_CONTROLS = /[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F-\u009F]/;
// eslint-disable-next-line no-control-regex -- the point is to remove them
const TITLE_CONTROLS = /[\u0000-\u001F\u007F-\u009F]/;
const globally = (pattern: RegExp): RegExp => new RegExp(pattern.source, pattern.flags + "g");
const LONE_SURROGATES = /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/g;

/** Replaces unpaired surrogates, which `encodeURIComponent` refuses and UTF-8 cannot hold. */
export function wellFormed(text: string): string {
  return text.replace(LONE_SURROGATES, "�");
}

/**
 * Text an issue can carry: no control characters beyond newline, carriage
 * return and tab; no bidirectional overrides (which can reorder what a
 * reader sees); no unpaired surrogates. Mirrors `validate_issue_payload`.
 */
export function sanitizeForIssue(text: string): string {
  return wellFormed(text).replace(globally(BODY_CONTROLS), "").replace(globally(FORMAT_CHARS), "");
}

/** The first `max` code points: never splits a surrogate pair. */
export function truncateCodePoints(text: string, max: number): string {
  if (max <= 0) return "";
  let count = 0;
  let end = 0;
  for (const point of text) {
    if (count === max) break;
    count += 1;
    end += point.length;
  }
  return text.slice(0, end);
}

/** UTF-8 length of the text. */
export function utf8Length(text: string): number {
  return new TextEncoder().encode(wellFormed(text)).length;
}

/** The longest prefix, by code points, that fits `maxBytes` of UTF-8. */
export function truncateUtf8(text: string, maxBytes: number): string {
  const clean = wellFormed(text);
  if (utf8Length(clean) <= maxBytes) return clean;
  let low = 0;
  let high = [...clean].length;
  while (low < high) {
    const mid = Math.ceil((low + high) / 2);
    if (utf8Length(truncateCodePoints(clean, mid)) <= maxBytes) low = mid;
    else high = mid - 1;
  }
  return truncateCodePoints(clean, low);
}

function encodedLength(text: string): number {
  return encodeURIComponent(wellFormed(text)).length;
}

/** A code fence longer than any run of backticks inside `text`. */
function fenceFor(text: string): string {
  const longest = (text.match(/`+/g) ?? []).reduce((max, run) => Math.max(max, run.length), 0);
  return "`".repeat(Math.max(3, longest + 1));
}

function fenced(text: string): string {
  const fence = fenceFor(text);
  return fence + "\n" + text + "\n" + fence;
}

/** The dialog's headline for each kind of crash. */
export function crashHeadline(kind: CrashKind): string {
  switch (kind) {
    case "panic":
      return "Waylode quit unexpectedly";
    case "web_content":
      return "Waylode's window crashed";
    case "unclean_exit":
      return "Waylode did not shut down cleanly";
  }
}

/** What happened, in a sentence, for the top of the dialog. */
export function crashSummary(kind: CrashKind): string {
  switch (kind) {
    case "panic":
      return "The last session ended in an internal error. Nothing has been sent. Review and edit the report below, then choose what to do with it.";
    case "web_content":
      return "The window's web content process stopped and had to be reloaded. Nothing has been sent. Review and edit the report below, then choose what to do with it.";
    case "unclean_exit":
      return "The last session ended without the normal quit path, for example after a force quit, a power loss, or the system ending the process. Nothing has been sent.";
  }
}

function utcStamp(epochSecs: number): string {
  const date = new Date(epochSecs * 1000);
  return Number.isNaN(date.getTime()) ? "unknown" : date.toISOString().replace(/\.\d{3}Z$/, "Z");
}

function firstLine(text: string): string {
  return text.split(/\r?\n/, 1)[0]?.trim() ?? "";
}

/** The issue title: single line, bounded, and the template's own `bug: ` prefix. */
export function issueTitle(marker: CrashMarker): string {
  const subject = firstLine(sanitizeForIssue(marker.message));
  const base = `bug: ${crashHeadline(marker.kind)}`;
  const full = marker.kind === "panic" && subject ? `${base}: ${subject}` : base;
  const clean = sanitizeForIssue(full).replace(/\s+/g, " ").trim();
  const cut = truncateCodePoints(clean, MAX_TITLE_CHARS);
  return cut.length < clean.length ? cut.trimEnd() + "…" : cut;
}

/**
 * The title as the person left it, made safe to send: home folder shown as
 * ~, credential-shaped text redacted again (they may have pasted one), one
 * line, no control or invisible characters, bounded.
 */
export function cleanTitle(raw: string, homeDir: string): string {
  const scrubbed = sanitizeForIssue(redactDiagnosticText(scrubHomeDir(raw, homeDir)));
  const clean = scrubbed.replace(/\s+/g, " ").trim();
  const cut = truncateCodePoints(clean, MAX_TITLE_CHARS);
  return cut.length < clean.length ? cut.trimEnd() + "…" : cut;
}

/** The title the dialog starts with. */
export function defaultTitle(view: CrashReportView): string {
  return cleanTitle(issueTitle(view.marker), view.home_dir);
}

/**
 * The report text exactly as it will leave: credential-shaped text redacted
 * once more (the Rust side did it before the person could edit), invisible
 * characters removed, within the posted size limit. The clipboard, the link
 * and the post all carry this, so they agree with each other.
 */
export function outgoingText(text: string): string {
  return truncateUtf8(sanitizeForIssue(redactDiagnosticText(text)), MAX_BODY_BYTES);
}

/** The recent-log section on its own, so the checkbox can add and remove it exactly. */
export function logsSection(view: CrashReportView): string {
  const lines = view.log_tail
    .slice(-MAX_REPORT_LOG_LINES)
    .map((line) => scrubHomeDir(line, view.home_dir));
  let text = lines.join("\n");
  if (utf8Length(text) > MAX_REPORT_LOG_BYTES) {
    // Keep the end: the last lines before the crash are the ones that matter.
    const kept: string[] = [];
    let bytes = 0;
    for (let i = lines.length - 1; i >= 0; i -= 1) {
      const cost = utf8Length(lines[i]) + 1;
      if (bytes + cost > MAX_REPORT_LOG_BYTES) break;
      bytes += cost;
      kept.unshift(lines[i]);
    }
    text = kept.join("\n");
  }
  const heading = `Recent log (${text ? text.split("\n").length : 0} lines from the crashed session, redacted):`;
  const body = text ? fenced(sanitizeForIssue(text)) : "(none)";
  const note = view.log_note ? `\n${view.log_note}` : "";
  return `${heading}\n${body}${note}`;
}

/** The report as a person first sees it, without logs. */
export function buildReport(view: CrashReportView, options: { includeLogs: boolean }): string {
  const { marker } = view;
  const scrub = (text: string) => sanitizeForIssue(scrubHomeDir(text, view.home_dir));
  const parts: string[] = [
    `Waylode crash report: ${crashHeadline(marker.kind)}`,
    [
      `Version: v${marker.version} (${marker.channel}, ${marker.build} build)`,
      `OS: ${marker.os} ${marker.arch}`,
      `Kind: ${marker.kind}`,
      `${marker.kind === "unclean_exit" ? "Session started" : "When"}: ${utcStamp(marker.at_secs)}`,
    ].join("\n"),
  ];
  if (marker.message.trim()) parts.push("Message:\n" + fenced(scrub(marker.message)));
  if (marker.location.trim()) parts.push(`Location: ${scrub(marker.location)}`);
  if (marker.backtrace.length > 0) {
    parts.push("Backtrace:\n" + fenced(scrub(marker.backtrace.join("\n"))));
  }
  if (options.includeLogs) parts.push(logsSection(view));
  return truncateUtf8(parts.join("\n\n"), MAX_BODY_BYTES);
}

/**
 * Applies the "Include recent logs" checkbox to text the person may have
 * edited: the section is added or removed exactly, and nothing else they typed
 * is touched. If they edited the section itself, it cannot be found to remove,
 * and is left for them.
 */
export function withLogs(text: string, view: CrashReportView, include: boolean): string {
  const section = logsSection(view);
  if (include) {
    return text.includes(section) ? text : truncateUtf8(text.trimEnd() + "\n\n" + section, MAX_BODY_BYTES);
  }
  return text.includes(section) ? text.replace("\n\n" + section, "").replace(section, "").trimEnd() : text;
}

export interface IssuePayload {
  title: string;
  body: string;
}

/** What `validate_issue_payload` would refuse, found before anything runs. */
export function payloadProblem(payload: IssuePayload): string | null {
  const title = payload.title.trim();
  if (!title) return "The title is empty.";
  if ([...title].length > 256) return "The title is longer than 256 characters.";
  if (TITLE_CONTROLS.test(title)) return "The title contains a line break or control character.";
  if (FORMAT_CHARS.test(title)) return "The title contains an invisible or text-direction character.";
  if (utf8Length(payload.body) > 64 * 1024) return "The report is longer than 64 KiB.";
  if (BODY_CONTROLS.test(payload.body)) return "The report contains a control character.";
  if (FORMAT_CHARS.test(payload.body)) return "The report contains an invisible or text-direction character.";
  if (!payload.body.trim()) return "The report is empty.";
  return null;
}

/** The exact title and body that a post would send, made safe to send. */
export function postPayload(view: CrashReportView, title: string, text: string): IssuePayload {
  return { title: cleanTitle(title, view.home_dir), body: outgoingText(text) };
}

export interface IssueUrl {
  url: string;
  /** True when the report did not fit the link whole. */
  truncated: boolean;
}

function summaryField(marker: CrashMarker): string {
  return `${crashHeadline(marker.kind)}. The full crash report is in the diagnostics field below.`;
}

function reproductionField(): string {
  return "Not a user-driven reproduction: Waylode recorded this crash and offered the report on the next launch.";
}

/**
 * The prefilled "new issue" link for the `bug_report.yml` form.
 *
 * Fields are prefilled by their form `id` (GitHub documents the `id` as the
 * identifier for URL prefills); dropdowns are left alone because their
 * prefill is not documented, and `labels` is never set because GitHub answers
 * a label the viewer may not apply with a 404. `title` must already be
 * clean (see `cleanTitle`). The report goes in
 * `diagnostics`, cut at a code-point boundary until the whole encoded URL
 * fits `budget`, with a note saying it was cut. The clipboard carries the rest.
 */
export function buildIssueUrl(
  marker: CrashMarker,
  title: string,
  report: string,
  budget: number = MAX_ISSUE_URL_CHARS,
): IssueUrl {
  const base = `${REPOSITORY_URL}/issues/new`;
  const fixed = (diagnostics: string): string => {
    const query = [
      ["template", "bug_report.yml"],
      ["title", title],
      ["what-happened", summaryField(marker)],
      ["reproduction", reproductionField()],
      ["version", marker.version],
      ["diagnostics", diagnostics],
    ]
      .map(([key, value]) => `${key}=${encodeURIComponent(wellFormed(value))}`)
      .join("&");
    return `${base}?${query}`;
  };
  const clean = outgoingText(report);
  const whole = fixed(clean);
  if (whole.length <= budget) return { url: whole, truncated: false };
  const room = budget - fixed("").length - encodedLength(URL_TRUNCATION_NOTE);
  if (room <= 0) return { url: fixed(""), truncated: true };
  const points = [...clean];
  let low = 0;
  let high = points.length;
  while (low < high) {
    const mid = Math.ceil((low + high) / 2);
    if (encodedLength(points.slice(0, mid).join("")) <= room) low = mid;
    else high = mid - 1;
  }
  const url = fixed(points.slice(0, low).join("") + URL_TRUNCATION_NOTE);
  return { url, truncated: true };
}

// ---- the actions the dialog runs, with their effects injected -------------

/**
 * The effects the dialog's actions need, injected so the actions are testable.
 * The real ones are in `crashIpc.ts`, where the command names are static for
 * `check:ipc`.
 */
export interface CrashDeps {
  pending: () => Promise<CrashReportView | null>;
  resolve: (args: { signature: string; dontAskAgain: boolean }) => Promise<void>;
  post: (args: { signature: string; title: string; body: string }) => Promise<string>;
  copy: (text: string) => Promise<boolean>;
  open: (url: string) => Promise<void>;
}

/**
 * The crash to offer, or null. When the offer is off nothing is asked of the
 * backend at all, so turning the setting off is not a quiet way of reading it.
 */
export async function loadPendingCrash(deps: CrashDeps, offerEnabled: boolean): Promise<CrashReportView | null> {
  if (!offerEnabled) return null;
  return deps.pending();
}

/** "Don't send" and "Don't ask again for this crash". */
export async function resolveCrash(deps: CrashDeps, view: CrashReportView, dontAskAgain: boolean): Promise<void> {
  await deps.resolve({ signature: view.signature, dontAskAgain });
}

/**
 * "Open in browser": the whole report to the clipboard, then the prefilled
 * form. The crash is only forgotten once the browser was actually asked to
 * open; a failed open leaves it for another try.
 */
export async function openInBrowser(
  deps: CrashDeps,
  view: CrashReportView,
  title: string,
  text: string,
): Promise<{ copied: boolean; truncated: boolean }> {
  const report = outgoingText(text);
  const copied = await deps.copy(report);
  const { url, truncated } = buildIssueUrl(view.marker, cleanTitle(title, view.home_dir), report);
  await deps.open(url);
  await resolveCrash(deps, view, false);
  return { copied, truncated };
}

/**
 * "Post with my GitHub account": the exact payload the person confirmed,
 * checked again here, and posted by the backend as their own `gh` user.
 * Resolves to the issue URL.
 */
export async function postToUpstream(
  deps: CrashDeps,
  view: CrashReportView,
  title: string,
  text: string,
): Promise<string> {
  const payload = postPayload(view, title, text);
  const problem = payloadProblem(payload);
  if (problem) throw new Error(problem);
  return deps.post({ signature: view.signature, title: payload.title, body: payload.body });
}
