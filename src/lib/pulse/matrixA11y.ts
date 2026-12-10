/**
 * Accessibility and matrix-layout helpers for Repository Pulse charts.
 *
 * Keeps `PulseHeatmap.svelte` and `PulsePunchCard.svelte` on native HTML
 * `<table>` semantics (WCAG 2.2 SC 1.3.1, SC 4.1.2) by transposing column-major
 * heatmap weeks into day-of-week rows, computing `<thead>` month column spans,
 * and formatting consistent accessible labels for every cell.
 */

import type { HeatmapDay, HeatmapWeek, PunchCardCell } from "./types";

export interface PulseDayDescriptor {
  readonly dayIndex: number;
  readonly shortLabel: string;
  readonly fullLabel: string;
  readonly showHeatmapLabel: boolean;
}

/** Sunday (0) through Saturday (6) descriptors shared by Pulse matrix tables. */
export const PULSE_DAYS: readonly PulseDayDescriptor[] = [
  { dayIndex: 0, shortLabel: "Sun", fullLabel: "Sunday", showHeatmapLabel: true },
  { dayIndex: 1, shortLabel: "Mon", fullLabel: "Monday", showHeatmapLabel: false },
  { dayIndex: 2, shortLabel: "Tue", fullLabel: "Tuesday", showHeatmapLabel: true },
  { dayIndex: 3, shortLabel: "Wed", fullLabel: "Wednesday", showHeatmapLabel: false },
  { dayIndex: 4, shortLabel: "Thu", fullLabel: "Thursday", showHeatmapLabel: true },
  { dayIndex: 5, shortLabel: "Fri", fullLabel: "Friday", showHeatmapLabel: false },
  { dayIndex: 6, shortLabel: "Sat", fullLabel: "Saturday", showHeatmapLabel: true },
];

/** Row-major slice of the contribution calendar for one day of the week. */
export interface HeatmapRow {
  readonly dayIndex: number;
  readonly shortLabel: string;
  readonly fullLabel: string;
  readonly showVisibleLabel: boolean;
  readonly days: readonly (HeatmapDay | null)[];
}

/** Contiguous month header group covering one or more week columns in `<thead>`. */
export interface HeatmapMonthSpan {
  readonly name: string;
  readonly fullName: string;
  readonly startWeekIndex: number;
  readonly colSpan: number;
}

/**
 * Transposes column-major `HeatmapWeek[]` (53 weeks x 7 days) into 7 row-major
 * day-of-week rows so `PulseHeatmap.svelte` can render a native `<table>`
 * where each `<tr>` is a day of the week and each `<td>` aligns under its month.
 */
export function transposeHeatmapWeeks(weeks: readonly HeatmapWeek[]): readonly HeatmapRow[] {
  return PULSE_DAYS.map((day) => ({
    dayIndex: day.dayIndex,
    shortLabel: day.shortLabel,
    fullLabel: day.fullLabel,
    showVisibleLabel: day.showHeatmapLabel,
    days: weeks.map((week) => week.days[day.dayIndex] ?? null),
  }));
}

/**
 * Groups contiguous week columns by the calendar month of each week's first
 * non-null day so `<thead>` `<th scope="col" colspan={...}>` headers always
 * span exactly `weeks.length` columns.
 */
export function computeHeatmapMonthSpans(
  weeks: readonly HeatmapWeek[],
): readonly HeatmapMonthSpan[] {
  if (weeks.length === 0) return [];

  const spans: {
    monthKey: number | null;
    name: string;
    fullName: string;
    startWeekIndex: number;
    colSpan: number;
  }[] = [];

  for (const week of weeks) {
    const firstDay = week.days.find((d): d is HeatmapDay => d !== null);
    if (!firstDay) {
      const prev = spans[spans.length - 1];
      if (prev) {
        prev.colSpan += 1;
      } else {
        spans.push({
          monthKey: null,
          name: "",
          fullName: "Unlabeled weeks",
          startWeekIndex: week.weekIndex,
          colSpan: 1,
        });
      }
      continue;
    }

    const d = new Date(firstDay.timestamp);
    const monthKey = d.getFullYear() * 12 + d.getMonth();
    const prev = spans[spans.length - 1];
    if (prev && prev.monthKey === monthKey) {
      prev.colSpan += 1;
    } else {
      spans.push({
        monthKey,
        name: d.toLocaleString("default", { month: "short" }),
        fullName: d.toLocaleString("default", { month: "long", year: "numeric" }),
        startWeekIndex: week.weekIndex,
        colSpan: 1,
      });
    }
  }

  return spans.map(({ name, fullName, startWeekIndex, colSpan }) => ({
    name,
    fullName,
    startWeekIndex,
    colSpan,
  }));
}

/**
 * Formats a descriptive accessible label for a contribution calendar cell.
 * Active days rendered as `<button>` include an action hint when `interactive`
 * is true; zero-commit days remain concise read-only summaries.
 */
export function formatHeatmapDayLabel(day: HeatmapDay, interactive = false): string {
  const commitWord = day.count === 1 ? "commit" : "commits";
  if (day.count === 0) {
    return `${day.date}: 0 commits`;
  }
  const summary = `${day.date}: ${day.count} ${commitWord} (+${day.additions} / -${day.deletions})`;
  return interactive ? `${summary}. Filter history by this date` : summary;
}

/** Formats a 24-hour index (0..23) as a compact 12-hour clock label. */
export function formatPunchCardHour(hour: number): string {
  if (hour === 0) return "12am";
  if (hour === 12) return "12pm";
  return hour < 12 ? `${hour}am` : `${hour - 12}pm`;
}

/**
 * Formats accessible cell text for a punch card slot. Row (`th scope="row"`)
 * and column (`th scope="col"`) headers already announce day and hour, so the
 * cell text carries the commit count and churn directly.
 */
export function formatPunchCardCellLabel(
  cell: Pick<PunchCardCell, "count" | "churn"> | null | undefined,
): string {
  const count = cell?.count ?? 0;
  const churn = cell?.churn ?? 0;
  const commitWord = count === 1 ? "commit" : "commits";
  const lineWord = churn === 1 ? "line" : "lines";
  return `${count} ${commitWord}, ${churn.toLocaleString()} ${lineWord} churned`;
}
