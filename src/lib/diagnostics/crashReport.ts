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
  /** Short commit, "-dirty" for a modified tree, and the target triple; "" in an older marker. */
  build_id: string;
  /** The process outlived the failure and later quit normally. */
  recovered: boolean;
}

/** Mirrors `CrashReportView` in the same file. */
export interface CrashReportView {
  marker: CrashMarker;
  /** The same crash in any release: what duplicates are found by. */
  signature: string;
  /** One report: what a retried post is found by. */
  report_id: string;
  home_dir: string;
  log_tail: string[];
  log_note: string | null;
}

/** Mirrors `IssueHit` in src-tauri/src/github/upstream.rs. */
export interface IssueHit {
  number: number;
  title: string;
  url: string;
  state: string;
}

/** Mirrors `DuplicateCheck`: "unavailable" is never "none". */
export type DuplicateStatus = "found" | "none" | "unavailable";

export interface DuplicateCheck {
  status: DuplicateStatus;
  hits: IssueHit[];
  reason: string | null;
}

/** Mirrors `Preflight`: what the confirmation step shows before posting. */
export interface Preflight {
  identity: string | null;
  identity_error: string | null;
  duplicates: DuplicateCheck;
  blocked: string | null;
}

/** Mirrors `PostOutcome`. */
export interface PostOutcome {
  url: string;
  already_posted: boolean;
}

/** Mirrors `CrashBundle`. */
export interface CrashBundle {
  path: string;
  redacted_count: number;
}

/** Mirrors `SafeModeStatus`. */
export interface SafeModeStatus {
  active: boolean;
  reason: string | null;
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
// biome-ignore lint/suspicious/noControlCharactersInRegex: intentional control-character/ANSI pattern
const BODY_CONTROLS = /[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F-\u009F]/;
// eslint-disable-next-line no-control-regex -- the point is to remove them
// biome-ignore lint/suspicious/noControlCharactersInRegex: intentional control-character/ANSI pattern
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

/** What a crash is called: a panic the process survived is not "quit unexpectedly". */
type Describable = Pick<CrashMarker, "kind" | "recovered">;

/** The dialog's headline for each kind of crash. */
export function crashHeadline(marker: Describable): string {
  if (marker.recovered && marker.kind === "panic")
    return "Waylode recovered from an internal error";
  switch (marker.kind) {
    case "panic":
      return "Waylode quit unexpectedly";
    case "web_content":
      return "Waylode's window crashed";
    case "unclean_exit":
      return "Waylode did not shut down cleanly";
  }
}

/** What happened, in a sentence, for the top of the dialog. */
export function crashSummary(marker: Describable): string {
  if (marker.recovered && marker.kind === "panic") {
    return "Waylode hit an internal error, kept running, and has since quit normally. Nothing has been sent. Review and edit the report below, then choose what to do with it.";
  }
  switch (marker.kind) {
    case "panic":
      return "The last session ended in an internal error. Nothing has been sent. Review and edit the report below, then choose what to do with it.";
    case "web_content":
      return "The window's web content process stopped and had to be reloaded. Nothing has been sent. Review and edit the report below, then choose what to do with it.";
    case "unclean_exit":
      return "The last session ended without the normal quit path, for example after a force quit, a power loss, or the system ending the process. Nothing has been sent.";
  }
}

/** Whether the dialog stays a small notice until the person asks to review it. */
export function isQuietCrash(marker: Describable): boolean {
  return marker.kind === "unclean_exit" || marker.recovered;
}

/**
 * Why Post is unavailable for this crash, or null. A debug or uncommitted
 * build's crash is a developer's own, and its commit id names no code anyone
 * else has. The backend refuses the same crashes; the browser path stays open.
 */
export function postBlockedReason(marker: Pick<CrashMarker, "build" | "build_id">): string | null {
  if (marker.build === "debug")
    return "That crash is from a debug build, which does not post reports.";
  if (marker.build_id.includes("-dirty")) {
    return "That crash is from a build with uncommitted changes, which does not post reports.";
  }
  const id = marker.build_id.trim();
  if (id === "" || id.startsWith("unknown")) {
    return "That crash is from a build that does not know its own commit, which does not post reports.";
  }
  return null;
}

function utcStamp(epochSecs: number): string {
  const date = new Date(epochSecs * 1000);
  return Number.isNaN(date.getTime()) ? "unknown" : date.toISOString().replace(/\.\d{3}Z$/, "Z");
}

function firstLine(text: string): string {
  return text.split(/\r?\n/, 1)[0]?.trim() ?? "";
}

const FOOTER_LINE = /^Crash-(?:Report-Id|Signature): .*$/;

/**
 * The two lines that make a report findable: the signature (the same crash in
 * any release, what duplicates are searched by) and the id (this one report,
 * what a retried post is matched by). The backend refuses a body without them.
 */
export function footerLines(view: Pick<CrashReportView, "signature" | "report_id">): string[] {
  return [`Crash-Report-Id: ${view.report_id}`, `Crash-Signature: ${view.signature}`];
}

/** Separates any signature or id lines from the rest of a report. */
export function splitFooter(text: string): { footer: string[]; rest: string } {
  const footer: string[] = [];
  const kept: string[] = [];
  for (const line of text.split("\n")) {
    if (FOOTER_LINE.test(line.trimEnd())) footer.push(line.trimEnd());
    else kept.push(line);
  }
  return { footer, rest: kept.join("\n").trim() };
}

/** The issue search that finds earlier reports of this crash, for the browser path. */
export function similarReportsUrl(view: Pick<CrashReportView, "signature">): string {
  return `${REPOSITORY_URL}/issues?q=${encodeURIComponent(`"${view.signature}" in:body`)}`;
}

/** The issue title: single line, bounded, and the template's own `bug: ` prefix. */
export function issueTitle(marker: CrashMarker): string {
  const subject = firstLine(sanitizeForIssue(marker.message));
  const base = `bug: ${crashHeadline(marker)}`;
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
 * characters removed, and the signature and id lines present whatever was
 * edited, all within the posted size limit. The clipboard, the link and the
 * post carry this text, so they agree with each other.
 */
export function outgoingText(view: CrashReportView, text: string): string {
  const { rest } = splitFooter(sanitizeForIssue(redactDiagnosticText(text)));
  // Any id line in the text is replaced by the real one, so an edited or
  // pasted line can never leave next to (or instead of) the genuine pair.
  const tail = "\n\n" + footerLines(view).join("\n");
  return truncateUtf8(rest, MAX_BODY_BYTES - utf8Length(tail)).trimEnd() + tail;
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
    `Waylode crash report: ${crashHeadline(marker)}`,
    [
      `Version: v${marker.version} (${marker.channel}, ${marker.build} build)`,
      `Build: ${marker.build_id || "unknown"}`,
      `OS: ${marker.os} ${marker.arch}`,
      `Kind: ${marker.kind}${marker.recovered ? " (recovered: the app kept running)" : ""}`,
      `${marker.kind === "unclean_exit" ? "Session started" : "When"}: ${utcStamp(marker.at_secs)}`,
    ].join("\n"),
  ];
  if (marker.message.trim()) parts.push("Message:\n" + fenced(scrub(marker.message)));
  if (marker.location.trim()) parts.push(`Location: ${scrub(marker.location)}`);
  if (marker.backtrace.length > 0) {
    parts.push("Backtrace:\n" + fenced(scrub(marker.backtrace.join("\n"))));
  }
  if (options.includeLogs) parts.push(logsSection(view));
  parts.push(footerLines(view).join("\n"));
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
    return text.includes(section)
      ? text
      : truncateUtf8(text.trimEnd() + "\n\n" + section, MAX_BODY_BYTES);
  }
  return text.includes(section)
    ? text
        .replace("\n\n" + section, "")
        .replace(section, "")
        .trimEnd()
    : text;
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
  if (FORMAT_CHARS.test(title))
    return "The title contains an invisible or text-direction character.";
  if (utf8Length(payload.body) > 64 * 1024) return "The report is longer than 64 KiB.";
  if (BODY_CONTROLS.test(payload.body)) return "The report contains a control character.";
  if (FORMAT_CHARS.test(payload.body))
    return "The report contains an invisible or text-direction character.";
  if (!payload.body.trim()) return "The report is empty.";
  return null;
}

/** The exact title and body that a post would send, made safe to send. */
export function postPayload(view: CrashReportView, title: string, text: string): IssuePayload {
  return { title: cleanTitle(title, view.home_dir), body: outgoingText(view, text) };
}

export interface IssueUrl {
  url: string;
  /** True when the report did not fit the link whole. */
  truncated: boolean;
}

function summaryField(marker: CrashMarker): string {
  return `${crashHeadline(marker)}. The full crash report is in the diagnostics field below.`;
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
  view: CrashReportView,
  title: string,
  report: string,
  budget: number = MAX_ISSUE_URL_CHARS,
): IssueUrl {
  const { marker } = view;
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
  // The signature and id lines go first: a link is cut from its end, and the
  // lines that find a duplicate must survive the cut.
  const { footer, rest } = splitFooter(outgoingText(view, report));
  const clean =
    [...footer, `Similar reports: ${similarReportsUrl(view)}`].join("\n") + "\n\n" + rest;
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
  preflight: (args: { signature: string }) => Promise<Preflight>;
  post: (args: { signature: string; title: string; body: string }) => Promise<PostOutcome>;
  comment: (args: { signature: string; issueNumber: number; body: string }) => Promise<string>;
  bundle: (args: { signature: string }) => Promise<CrashBundle>;
  safeMode: () => Promise<SafeModeStatus>;
  /** Leaves a crash-loop safe mode; says whether safe mode the person asked for is still on. */
  clearSafeMode: () => Promise<SafeModeStatus>;
  copy: (text: string) => Promise<boolean>;
  open: (url: string) => Promise<void>;
}

/**
 * The crash to offer, or null. When the offer is off nothing is asked of the
 * backend at all, so turning the setting off is not a quiet way of reading it.
 */
export async function loadPendingCrash(
  deps: CrashDeps,
  offerEnabled: boolean,
): Promise<CrashReportView | null> {
  if (!offerEnabled) return null;
  return deps.pending();
}

/** "Don't send" and "Don't ask again for this crash". */
export async function resolveCrash(
  deps: CrashDeps,
  view: CrashReportView,
  dontAskAgain: boolean,
): Promise<void> {
  await deps.resolve({ signature: view.signature, dontAskAgain });
}

/**
 * What the confirmation step shows. A backend failure is a failed check, said
 * so: it is never turned into "no duplicates" or an account that is not there.
 */
export async function loadPreflight(deps: CrashDeps, view: CrashReportView): Promise<Preflight> {
  try {
    return await deps.preflight({ signature: view.signature });
  } catch (failure) {
    const reason = failure instanceof Error ? failure.message : String(failure);
    return {
      identity: null,
      identity_error: reason,
      duplicates: { status: "unavailable", hits: [], reason },
      blocked: postBlockedReason(view.marker),
    };
  }
}

/**
 * "Open in browser": the whole report to the clipboard, then the prefilled
 * form. The crash is only forgotten once the browser was actually asked to
 * open; a failed open leaves it for another try. `recorded` is false when the
 * browser opened but the answer could not be written down, so the caller can
 * close the dialog and say why.
 */
export async function openInBrowser(
  deps: CrashDeps,
  view: CrashReportView,
  title: string,
  text: string,
): Promise<{ copied: boolean; truncated: boolean; recorded: boolean }> {
  const report = outgoingText(view, text);
  const copied = await deps.copy(report);
  const { url, truncated } = buildIssueUrl(view, cleanTitle(title, view.home_dir), report);
  await deps.open(url);
  try {
    await resolveCrash(deps, view, false);
    return { copied, truncated, recorded: true };
  } catch {
    return { copied, truncated, recorded: false };
  }
}

/**
 * "Post with my GitHub account": the exact payload the person confirmed,
 * checked again here, and posted by the backend as their own `gh` user.
 */
export async function postToUpstream(
  deps: CrashDeps,
  view: CrashReportView,
  title: string,
  text: string,
): Promise<PostOutcome> {
  const payload = postPayload(view, title, text);
  const problem = payloadProblem(payload);
  if (problem) throw new Error(problem);
  return deps.post({ signature: view.signature, title: payload.title, body: payload.body });
}

/** The short comment added to an issue that already reports this crash. */
export function plusOneComment(view: CrashReportView): string {
  const { marker } = view;
  const line = `Another occurrence: v${marker.version} (${marker.channel}, ${marker.build_id || "unknown"}) on ${marker.os} ${marker.arch}.`;
  return outgoingText(view, line + "\n\n" + footerLines(view).join("\n"));
}

/** "Add a +1 comment" on one of the issues the duplicate search listed. */
export async function commentOnIssue(
  deps: CrashDeps,
  view: CrashReportView,
  issueNumber: number,
): Promise<string> {
  return deps.comment({ signature: view.signature, issueNumber, body: plusOneComment(view) });
}
