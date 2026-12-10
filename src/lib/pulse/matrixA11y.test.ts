import { describe, expect, it } from "vitest";
import { computeHeatmap } from "./metrics";
import {
  PULSE_DAYS,
  computeHeatmapMonthSpans,
  formatHeatmapDayLabel,
  formatPunchCardCellLabel,
  formatPunchCardHour,
  transposeHeatmapWeeks,
} from "./matrixA11y";
import type { HeatmapDay, HeatmapWeek } from "./types";

function makeDay(date: string, dayOfWeek: number, count: number, additions = 0, deletions = 0): HeatmapDay {
  return {
    date,
    dayOfWeek,
    timestamp: new Date(`${date}T12:00:00`).getTime(),
    count,
    additions,
    deletions,
    churn: additions + deletions,
    level: count > 0 ? 1 : 0,
  };
}

describe("matrixA11y", () => {
  describe("transposeHeatmapWeeks", () => {
    it("transposes 53 week columns into 7 day-of-week rows", () => {
      const now = new Date(2026, 11, 10, 12, 0, 0).getTime();
      const weeks = computeHeatmap([], 53, now, "count");
      const rows = transposeHeatmapWeeks(weeks);

      expect(rows).toHaveLength(7);
      expect(rows.map((r) => r.shortLabel)).toEqual(["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"]);
      expect(rows.map((r) => r.showVisibleLabel)).toEqual([true, false, true, false, true, false, true]);

      for (let d = 0; d < 7; d++) {
        expect(rows[d].days).toHaveLength(53);
        for (let w = 0; w < 53; w++) {
          expect(rows[d].days[w]).toEqual(weeks[w].days[d]);
        }
      }
    });

    it("preserves null placeholders and handles empty input", () => {
      expect(transposeHeatmapWeeks([]).every((r) => r.days.length === 0)).toBe(true);

      const sparse: HeatmapWeek[] = [
        {
          weekIndex: 0,
          days: [null, makeDay("2026-12-07", 1, 2, 10, 4), null, null, null, null, null],
        },
      ];
      const rows = transposeHeatmapWeeks(sparse);
      expect(rows[0].days[0]).toBeNull();
      expect(rows[1].days[0]?.date).toBe("2026-12-07");
      expect(rows[6].days[0]).toBeNull();
    });
  });

  describe("computeHeatmapMonthSpans", () => {
    it("spans every week column exactly once across contiguous months", () => {
      const now = new Date(2026, 11, 10, 12, 0, 0).getTime();
      const weeks = computeHeatmap([], 53, now, "count");
      const spans = computeHeatmapMonthSpans(weeks);

      expect(spans.length).toBeGreaterThanOrEqual(12);
      const totalCols = spans.reduce((sum, s) => sum + s.colSpan, 0);
      expect(totalCols).toBe(53);
      expect(spans[0].startWeekIndex).toBe(0);
      for (const span of spans) {
        expect(span.colSpan).toBeGreaterThan(0);
        expect(span.name.length).toBeGreaterThan(0);
        expect(span.fullName.length).toBeGreaterThan(0);
      }
    });

    it("returns an empty array for empty weeks and handles all-null leading weeks", () => {
      expect(computeHeatmapMonthSpans([])).toEqual([]);

      const weeks: HeatmapWeek[] = [
        { weekIndex: 0, days: [null, null, null, null, null, null, null] },
        { weekIndex: 1, days: [makeDay("2026-01-04", 0, 1), null, null, null, null, null, null] },
        { weekIndex: 2, days: [makeDay("2026-01-11", 0, 1), null, null, null, null, null, null] },
      ];
      const spans = computeHeatmapMonthSpans(weeks);
      expect(spans.reduce((sum, s) => sum + s.colSpan, 0)).toBe(3);
      expect(spans).toHaveLength(2);
      expect(spans[0].colSpan).toBe(1);
      expect(spans[1].colSpan).toBe(2);
    });
  });

  describe("formatHeatmapDayLabel", () => {
    it("formats empty days without an interactive suffix", () => {
      const empty = makeDay("2026-12-10", 4, 0, 0, 0);
      expect(formatHeatmapDayLabel(empty)).toBe("2026-12-10: 0 commits");
      expect(formatHeatmapDayLabel(empty, true)).toBe("2026-12-10: 0 commits");
    });

    it("formats singular and plural active days with optional filter action hint", () => {
      const single = makeDay("2026-12-09", 3, 1, 12, 3);
      expect(formatHeatmapDayLabel(single)).toBe("2026-12-09: 1 commit (+12 / -3)");
      expect(formatHeatmapDayLabel(single, true)).toBe(
        "2026-12-09: 1 commit (+12 / -3). Filter history by this date",
      );

      const multi = makeDay("2026-12-10", 4, 5, 140, 20);
      expect(formatHeatmapDayLabel(multi, true)).toBe(
        "2026-12-10: 5 commits (+140 / -20). Filter history by this date",
      );
    });
  });

  describe("formatPunchCardHour", () => {
    it("formats all 24 hours consistently", () => {
      expect(formatPunchCardHour(0)).toBe("12am");
      expect(formatPunchCardHour(1)).toBe("1am");
      expect(formatPunchCardHour(11)).toBe("11am");
      expect(formatPunchCardHour(12)).toBe("12pm");
      expect(formatPunchCardHour(13)).toBe("1pm");
      expect(formatPunchCardHour(23)).toBe("11pm");
    });
  });

  describe("formatPunchCardCellLabel", () => {
    it("exposes commit count and churn for empty, singular, and plural slots", () => {
      expect(formatPunchCardCellLabel(null)).toBe("0 commits, 0 lines churned");
      expect(formatPunchCardCellLabel(undefined)).toBe("0 commits, 0 lines churned");
      expect(formatPunchCardCellLabel({ count: 0, churn: 0 })).toBe("0 commits, 0 lines churned");
      expect(formatPunchCardCellLabel({ count: 1, churn: 1 })).toBe("1 commit, 1 line churned");
      expect(formatPunchCardCellLabel({ count: 4, churn: 120 })).toBe("4 commits, 120 lines churned");
    });
  });

  it("defines all 7 days of the week in Sunday-first order", () => {
    expect(PULSE_DAYS).toHaveLength(7);
    expect(PULSE_DAYS[0].fullLabel).toBe("Sunday");
    expect(PULSE_DAYS[6].fullLabel).toBe("Saturday");
  });
});
