import { describe, expect, it } from "vitest";
import {
  calendarDaysBetween,
  computeCommitWindow,
  computeHeatmap,
  computeHotspotRisks,
  computeHygiene,
  computeLineChanges,
  computeLocTrend,
  computePeriodCompare,
  computePunchCard,
  computeRhythm,
  formatLocalDayKey,
  isConventionalCommit,
} from "./metrics";
import { startOfLocalDay } from "../metrics/commitCadence";
import type { PulseCommitSummary } from "./types";

function createMockCommit(overrides: Partial<PulseCommitSummary> = {}): PulseCommitSummary {
  return {
    sha: "abc1234567890",
    parents: ["def123"],
    timestamp: 1700000000,
    summary: "feat(core): implement pulse metrics",
    author_name: "Alice Dev",
    author_email: "alice@example.com",
    signature: "pgp",
    additions: 20,
    deletions: 5,
    files_changed: 3,
    is_merge: false,
    is_revert: false,
    co_authors: [],
    binary_files: 0,
    ...overrides,
  };
}

describe("isConventionalCommit", () => {
  it("recognizes standard conventional commits", () => {
    expect(isConventionalCommit("feat: new feature")).toBe(true);
    expect(isConventionalCommit("fix(parser): resolve buffer overflow")).toBe(true);
    expect(isConventionalCommit("docs: update README")).toBe(true);
    expect(isConventionalCommit("refactor(engine)!: break API")).toBe(true);
    expect(isConventionalCommit("chore: bump deps")).toBe(true);
  });

  it("rejects non-conventional commit messages", () => {
    expect(isConventionalCommit("fixed bug in UI")).toBe(false);
    expect(isConventionalCommit("update styles")).toBe(false);
    expect(isConventionalCommit("")).toBe(false);
  });

  it("accepts uppercase types, matching the backend parser", () => {
    expect(isConventionalCommit("FEAT: new feature")).toBe(true);
  });

  /**
   * `WIP:` used to be asserted as non-conventional here, but the canonical
   * parser (analyzer/conventional.rs) accepts any alphabetic type, so the
   * commit badges and the `type:` filter already counted it. The old
   * expectation encoded the frontend's drift, not the project's grammar.
   * scripts/conventional-grammar-contract.test.ts now pins the two together.
   */
  it("accepts types outside the classic vocabulary, as the backend does", () => {
    expect(isConventionalCommit("WIP: working on stuff")).toBe(true);
    expect(isConventionalCommit("hotfix: page is down")).toBe(true);
  });
});

describe("computeHeatmap", () => {
  it("handles empty commits list gracefully", () => {
    const fixedNow = new Date(2026, 8, 2, 12, 0, 0).getTime();
    const weeks = computeHeatmap([], 4, fixedNow);
    expect(weeks.length).toBe(4);
    for (const w of weeks) {
      expect(w.days.length).toBe(7);
      for (const d of w.days) {
        expect(d!.count).toBe(0);
        expect(d!.level).toBe(0);
      }
    }
  });

  it("buckets commits into the correct day and computes levels", () => {
    const fixedNow = new Date(2026, 8, 2, 12, 0, 0).getTime();
    const commitTime = Math.floor(fixedNow / 1000);
    const commits = [
      createMockCommit({ timestamp: commitTime, additions: 100, deletions: 20 }),
      createMockCommit({ timestamp: commitTime, additions: 50, deletions: 10 }),
    ];

    const weeks = computeHeatmap(commits, 2, fixedNow, "count");
    expect(weeks.length).toBe(2);

    const todayKey = formatLocalDayKey(fixedNow);
    let found = false;
    for (const w of weeks) {
      for (const d of w.days) {
        if (d!.date === todayKey) {
          found = true;
          expect(d!.count).toBe(2);
          expect(d!.additions).toBe(150);
          expect(d!.deletions).toBe(30);
          expect(d!.churn).toBe(180);
          expect(d!.level).toBeGreaterThan(0);
        }
      }
    }
    expect(found).toBe(true);
  });

  it("can assign level 4 when there is a distinct peak", () => {
    const fixedNow = new Date(2026, 8, 2, 12, 0, 0).getTime();
    const dayMs = 24 * 60 * 60 * 1000;
    const commits = [1, 2, 3, 8].flatMap((count, i) => {
      const ts = Math.floor((fixedNow - i * dayMs) / 1000);
      return Array.from({ length: count }, () => createMockCommit({ timestamp: ts }));
    });
    const weeks = computeHeatmap(commits, 2, fixedNow, "count");
    const levels = weeks.flatMap((w) => w.days.map((d) => d!.level));
    expect(Math.max(...levels)).toBe(4);
  });
});

describe("computeRhythm", () => {
  it("returns zero stats for empty commits", () => {
    const rhythm = computeRhythm([], 90);
    expect(rhythm.currentStreak).toBe(0);
    expect(rhythm.longestStreak).toBe(0);
    expect(rhythm.activeDaysInWindow).toBe(0);
  });

  it("calculates active streaks and gaps correctly", () => {
    const fixedNow = new Date(2026, 8, 2, 12, 0, 0).getTime();
    const oneDay = 24 * 60 * 60 * 1000;

    // Commits on today, yesterday, and 2 days ago (streak of 3)
    // Plus a commit 10 days ago (gap of 7 days)
    const t0 = Math.floor(fixedNow / 1000);
    const t1 = Math.floor((fixedNow - oneDay) / 1000);
    const t2 = Math.floor((fixedNow - 2 * oneDay) / 1000);
    const t10 = Math.floor((fixedNow - 10 * oneDay) / 1000);

    const commits = [
      createMockCommit({ timestamp: t0 }),
      createMockCommit({ timestamp: t1 }),
      createMockCommit({ timestamp: t2 }),
      createMockCommit({ timestamp: t10 }),
    ];

    const rhythm = computeRhythm(commits, 90, fixedNow);
    expect(rhythm.currentStreak).toBe(3);
    expect(rhythm.longestStreak).toBe(3);
    expect(rhythm.activeDaysInWindow).toBe(4);
    expect(rhythm.longestInactiveGap).toBe(7);
  });
});

describe("computePunchCard", () => {
  it("computes after hours percentage correctly", () => {
    // 1 commit on Sunday noon (weekend => after hours)
    // 1 commit on Monday 11pm (weekday night => after hours)
    // 1 commit on Monday 2pm (weekday work hour => standard)
    const sundayNoon = new Date(2026, 7, 30, 12, 0, 0).getTime() / 1000;
    const mondayNight = new Date(2026, 7, 31, 23, 0, 0).getTime() / 1000;
    const mondayAfternoon = new Date(2026, 7, 31, 14, 0, 0).getTime() / 1000;

    const commits = [
      createMockCommit({ timestamp: sundayNoon }),
      createMockCommit({ timestamp: mondayNight }),
      createMockCommit({ timestamp: mondayAfternoon }),
    ];

    const punch = computePunchCard(commits);
    expect(punch.totalCommits).toBe(3);
    expect(punch.afterHoursCommits).toBe(2);
    expect(punch.afterHoursPercentage).toBe(67);
    expect(punch.cells.length).toBe(168);
  });
});

describe("computeLineChanges", () => {
  it("aggregates weekly additions and deletions", () => {
    const fixedNow = new Date(2026, 8, 2, 12, 0, 0).getTime();
    const commits = [
      createMockCommit({
        timestamp: Math.floor(fixedNow / 1000),
        additions: 100,
        deletions: 25,
      }),
    ];

    const buckets = computeLineChanges(commits, 4, fixedNow);
    expect(buckets.length).toBe(4);
    const latest = buckets[buckets.length - 1];
    expect(latest.additions).toBe(100);
    expect(latest.deletions).toBe(25);
    expect(latest.net).toBe(75);
  });
});

describe("computeLocTrend", () => {
  it("reconstructs historical LOC trend from current LOC", () => {
    const day1 = new Date(2026, 7, 10, 10, 0, 0).getTime() / 1000;
    const day2 = new Date(2026, 7, 11, 10, 0, 0).getTime() / 1000;

    const commits = [
      createMockCommit({ timestamp: day1, additions: 50, deletions: 10 }), // net +40
      createMockCommit({ timestamp: day2, additions: 20, deletions: 10 }), // net +10
    ];

    // Current LOC is 1000
    // Total net was +50, so starting LOC was 950.
    // Day 1: 950 + 40 = 990
    // Day 2: 990 + 10 = 1000
    const trend = computeLocTrend(1000, commits);
    expect(trend.length).toBe(2);
    expect(trend[0].totalLoc).toBe(990);
    expect(trend[1].totalLoc).toBe(1000);
  });
});

describe("computeHygiene", () => {
  it("calculates percentages and median churn", () => {
    const commits = [
      createMockCommit({
        summary: "feat: add feature\n\nCo-authored-by: Bob <bob@example.com>",
        signature: "pgp",
        additions: 10,
        deletions: 0,
        is_merge: false,
      }),
      createMockCommit({
        summary: "Merge branch 'main'",
        signature: "none",
        additions: 0,
        deletions: 0,
        is_merge: true,
      }),
      createMockCommit({
        summary: "revert: fix bug",
        signature: "ssh",
        additions: 5,
        deletions: 5,
        is_revert: true,
      }),
    ];

    const hygiene = computeHygiene(commits);
    expect(hygiene.totalCommits).toBe(3);
    expect(hygiene.conventionalCount).toBe(2); // "feat:" and "revert:"
    expect(hygiene.signedCount).toBe(2); // "pgp" and "ssh"
    expect(hygiene.signedPercentage).toBe(67);
    expect(hygiene.mergeCount).toBe(1);
    expect(hygiene.mergePercentage).toBe(33);
    expect(hygiene.revertCount).toBe(1);
    expect(hygiene.coAuthorCount).toBe(0);
    expect(hygiene.medianChurn).toBe(10);
  });

  it("counts every signature format as signed and never reads one as unsigned", () => {
    const commits = (["pgp", "ssh", "x509", "other", "none"] as const).map((signature) =>
      createMockCommit({ signature }),
    );
    const hygiene = computeHygiene(commits);
    expect(hygiene.signedCount).toBe(4);
    expect(hygiene.signedPercentage).toBe(80);
    expect(hygiene.signatureUnknownCount).toBe(0);
  });

  it("leaves commits whose signature could not be read out of the share and reports them", () => {
    // 2 signed, 1 unsigned, 2 unread: the share is over the 3 that are known,
    // not 2 of 5 (which would call the unread ones unsigned).
    const commits = (["pgp", "ssh", "none", "unknown", "unknown"] as const).map((signature) =>
      createMockCommit({ signature }),
    );
    const hygiene = computeHygiene(commits);
    expect(hygiene.totalCommits).toBe(5);
    expect(hygiene.signedCount).toBe(2);
    expect(hygiene.signedPercentage).toBe(67);
    expect(hygiene.signatureUnknownCount).toBe(2);
  });

  it("states no share when no commit's signature could be read", () => {
    const hygiene = computeHygiene([
      createMockCommit({ signature: "unknown" }),
      createMockCommit({ signature: "unknown" }),
    ]);
    expect(hygiene.signedCount).toBe(0);
    expect(hygiene.signedPercentage).toBeNull();
    expect(hygiene.signatureUnknownCount).toBe(2);
  });

  it("counts co-authors from the trailer field, never the subject", () => {
    const commits = [
      createMockCommit({
        summary: "feat: add feature",
        co_authors: ["Bob <bob@example.com>"],
      }),
      createMockCommit({
        summary: "fix: typo",
        co_authors: [],
      }),
    ];
    const hygiene = computeHygiene(commits);
    expect(hygiene.coAuthorCount).toBe(1);
    expect(hygiene.coAuthorPercentage).toBe(50);
  });
});

describe("computeHotspotRisks", () => {
  it("joins churn with coverage report to calculate risk items", () => {
    const topFiles = [
      { path: "src/risky.ts", additions: 500, deletions: 200, commits_count: 15 },
      { path: "src/tested.ts", additions: 400, deletions: 100, commits_count: 10 },
      { path: "src/unknown.ts", additions: 50, deletions: 10, commits_count: 2 },
    ];

    const mockCoverage = {
      overall: { lines_found: 100, lines_hit: 50, percentage: 50 },
      files: [
        {
          path: "src/risky.ts",
          language: "ts",
          color_hex: "#3178c6",
          lines_found: 100,
          lines_hit: 20,
          percentage: 20,
        },
        {
          path: "src/tested.ts",
          language: "ts",
          color_hex: "#3178c6",
          lines_found: 100,
          lines_hit: 95,
          percentage: 95,
        },
      ],
      artifacts: [],
      truncated: false,
      languages: [],
      families: [],
    };

    const risks = computeHotspotRisks(topFiles, mockCoverage);
    expect(risks.length).toBe(3);
    // risky.ts has 700 churn and 20% coverage -> riskScore = 700 * 0.8 = 560
    expect(risks[0].path).toBe("src/risky.ts");
    expect(risks[0].riskLevel).toBe("critical");
    expect(risks[0].uncoveredLines).toBe(80);
    expect(risks[0].coverageStatus).toBe("hit");

    // tested.ts has 500 churn and 95% coverage -> riskScore = 500 * 0.05 = 25
    expect(risks[2].path).toBe("src/tested.ts");
    expect(risks[2].riskLevel).toBe("low");
  });

  it("does not treat an unscanned coverage report as untested", () => {
    const topFiles = [{ path: "src/risky.ts", additions: 500, deletions: 200, commits_count: 15 }];
    const risks = computeHotspotRisks(topFiles, null);
    expect(risks[0].coverageStatus).toBe("unscanned");
    expect(risks[0].coveragePercentage).toBeNull();
    expect(risks[0].riskLevel).not.toBe("critical");
  });
});

describe("computePeriodCompare", () => {
  it("calculates deltas between current 30d and prior 30d", () => {
    const nowMs = 1700000000 * 1000;

    const commits = [
      // Current period: 10d ago
      createMockCommit({ timestamp: 1700000000 - 10 * 86400, additions: 100, deletions: 20 }),
      createMockCommit({ timestamp: 1700000000 - 5 * 86400, additions: 50, deletions: 10 }),
      // Prior period: 40d ago
      createMockCommit({ timestamp: 1700000000 - 40 * 86400, additions: 50, deletions: 50 }),
    ];

    const deltas = computePeriodCompare(commits, nowMs, 30);
    expect(deltas.currentCommits).toBe(2);
    expect(deltas.priorCommits).toBe(1);
    expect(deltas.commitsDeltaPct).toBe(100); // 1 -> 2 (+100%)
    expect(deltas.currentAdds).toBe(150);
    expect(deltas.priorAdds).toBe(50);
    expect(deltas.addsDeltaPct).toBe(200); // 50 -> 150 (+200%)
  });

  const nowMs = 1700000000 * 1000;
  const ago = (days: number): number => 1700000000 - days * 86400;

  it("has no percentage when the prior period is empty, rather than +100%", () => {
    const deltas = computePeriodCompare(
      [createMockCommit({ timestamp: ago(3), additions: 40, deletions: 8 })],
      nowMs,
      30,
    );
    expect(deltas.currentCommits).toBe(1);
    expect(deltas.priorCommits).toBe(0);
    expect(deltas.commitsDeltaPct).toBeNull();
    expect(deltas.addsDeltaPct).toBeNull();
    expect(deltas.delsDeltaPct).toBeNull();
  });

  it("has no percentage when neither period has activity", () => {
    const deltas = computePeriodCompare([], nowMs, 30);
    expect(deltas.commitsDeltaPct).toBeNull();
    expect(deltas.addsDeltaPct).toBeNull();
    expect(deltas.delsDeltaPct).toBeNull();
  });

  it("still computes a real percentage, including a drop to zero, when the prior period had data", () => {
    const deltas = computePeriodCompare(
      [createMockCommit({ timestamp: ago(40), additions: 10, deletions: 4 })],
      nowMs,
      30,
    );
    expect(deltas.commitsDeltaPct).toBe(-100);
    expect(deltas.addsDeltaPct).toBe(-100);
    expect(deltas.delsDeltaPct).toBe(-100);
  });

  describe("priorWindowCovered", () => {
    it("is false when the scan was cut inside the prior period", () => {
      // Oldest commit is 45 days back: the prior period starts at 60.
      const deltas = computePeriodCompare(
        [createMockCommit({ timestamp: ago(3) }), createMockCommit({ timestamp: ago(45) })],
        nowMs,
        30,
        true,
      );
      expect(deltas.priorWindowCovered).toBe(false);
    });

    it("is false when a cut scan returned nothing at all", () => {
      expect(computePeriodCompare([], nowMs, 30, true).priorWindowCovered).toBe(false);
    });

    it("is true when a cut scan still reached past the start of the prior period", () => {
      const deltas = computePeriodCompare(
        [createMockCommit({ timestamp: ago(3) }), createMockCommit({ timestamp: ago(75) })],
        nowMs,
        30,
        true,
      );
      expect(deltas.priorWindowCovered).toBe(true);
    });

    it("is true for a complete scan, however young the history", () => {
      const deltas = computePeriodCompare(
        [createMockCommit({ timestamp: ago(3) })],
        nowMs,
        30,
        false,
      );
      expect(deltas.priorWindowCovered).toBe(true);
      // Omitting the argument means a complete scan, so existing callers keep compiling.
      expect(
        computePeriodCompare([createMockCommit({ timestamp: ago(3) })], nowMs).priorWindowCovered,
      ).toBe(true);
    });
  });
});

/** Epoch seconds for an ISO instant, so day bucketing stays explicit. */
function secondsAt(iso: string): number {
  return Math.floor(Date.parse(iso) / 1000);
}

describe("computeCommitWindow", () => {
  it("reports the population the caller handed it, not a trailing window", () => {
    // Construct morning and evening commits in the active local timezone so
    // non-UTC offsets (such as +05:30 or +13:00) do not split one local day into two.
    const morningSec = Math.floor(new Date(2024, 2, 12, 9, 0, 0, 0).getTime() / 1000);
    const eveningSec = Math.floor(new Date(2024, 2, 12, 21, 0, 0, 0).getTime() / 1000);
    const laterSec = Math.floor(new Date(2026, 8, 2, 12, 0, 0, 0).getTime() / 1000);
    const window = computeCommitWindow([
      createMockCommit({ timestamp: morningSec }),
      createMockCommit({ timestamp: eveningSec }),
      createMockCommit({ timestamp: laterSec }),
    ]);

    expect(window.commits).toBe(3);
    expect(window.activeDays).toBe(2);
    expect(window.firstDay).toBe("2024-03-12");
    expect(window.lastDay).toBe("2026-09-02");
  });

  it("counts distinct local calendar days, not distinct commits", () => {
    const noon = secondsAt("2025-05-05T12:00:00Z");
    const window = computeCommitWindow([
      createMockCommit({ timestamp: noon }),
      createMockCommit({ timestamp: noon + 60 }),
      createMockCommit({ timestamp: noon + 120 }),
    ]);

    expect(window.commits).toBe(3);
    expect(window.activeDays).toBe(1);
    expect(window.firstDay).toBe(window.lastDay);
  });

  it("does not let a zero timestamp invent an active day at the epoch", () => {
    const window = computeCommitWindow([
      createMockCommit({ timestamp: 0 }),
      createMockCommit({ timestamp: secondsAt("2025-05-05T12:00:00Z") }),
    ]);

    expect(window.commits).toBe(2);
    expect(window.activeDays).toBe(1);
    expect(window.firstDay).not.toContain("1970");
  });

  it("reports no window at all rather than a zero day for an empty scope", () => {
    expect(computeCommitWindow([])).toEqual({
      commits: 0,
      activeDays: 0,
      firstDay: null,
      lastDay: null,
    });
  });
});

describe("computeHygiene signature adversarial cases", () => {
  it("never produces NaN or Infinity for any all-one-kind repo", () => {
    for (const signature of ["none", "pgp", "ssh", "x509", "other", "unknown"] as const) {
      const hygiene = computeHygiene([createMockCommit({ signature })]);
      const share = hygiene.signedPercentage;
      if (signature === "unknown") {
        // Nothing was read, so there is no share: null, not a measured 0%.
        expect(share, signature).toBeNull();
      } else {
        expect(Number.isFinite(share), signature).toBe(true);
        expect(share).toBeGreaterThanOrEqual(0);
        expect(share).toBeLessThanOrEqual(100);
      }
    }
  });

  it("a single commit is 100 or 0, and an unread single commit has no share and one unread", () => {
    expect(computeHygiene([createMockCommit({ signature: "ssh" })]).signedPercentage).toBe(100);
    expect(computeHygiene([createMockCommit({ signature: "none" })]).signedPercentage).toBe(0);
    const unread = computeHygiene([createMockCommit({ signature: "unknown" })]);
    expect(unread.signedPercentage).toBeNull();
    expect(unread.signatureUnknownCount).toBe(1);
  });

  it("counts signed + unsigned + unread to the total, across a large mixed walk", () => {
    const kinds = ["pgp", "none", "unknown", "x509", "other", "none", "ssh"] as const;
    const commits = Array.from({ length: 25_000 }, (_, n) =>
      createMockCommit({ signature: kinds[n % kinds.length] }),
    );
    const hygiene = computeHygiene(commits);
    const unsigned = commits.filter((c) => c.signature === "none").length;
    expect(hygiene.signedCount + unsigned + hygiene.signatureUnknownCount).toBe(25_000);
  });

  /**
   * A payload from a backend that predates the rename still carries `gpg_status`
   * and no `signature`; a value outside the closed set is as much a version
   * skew. Neither is a statement that the commit is signed.
   */
  it("a missing or unrecognised signature value is not counted as signed", () => {
    const skewed = [
      createMockCommit({ signature: undefined as never }),
      createMockCommit({ signature: "G" as never }),
      createMockCommit({ signature: "" as never }),
    ];
    const hygiene = computeHygiene(skewed);
    expect(hygiene.signedCount).toBe(0);
  });
});

describe("DST and non-UTC timezone bucketing", () => {
  const activeZone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  const localSec = (year: number, month: number, day: number, hour = 12, minute = 0) =>
    Math.floor(new Date(year, month - 1, day, hour, minute, 0, 0).getTime() / 1000);

  it("counts exclusive calendar days accurately across spring-forward and fall-back transitions", () => {
    expect(calendarDaysBetween(localSec(2026, 3, 7) * 1000, localSec(2026, 3, 9) * 1000)).toBe(1);
    expect(calendarDaysBetween(localSec(2026, 10, 31) * 1000, localSec(2026, 11, 2) * 1000)).toBe(
      1,
    );
    expect(calendarDaysBetween(localSec(2026, 4, 4) * 1000, localSec(2026, 4, 6) * 1000)).toBe(1);
    expect(calendarDaysBetween(localSec(2026, 9, 26) * 1000, localSec(2026, 9, 28) * 1000)).toBe(1);
  });

  it("buckets heatmap days, streaks, and weekly line changes on exact local midnights across DST transitions", () => {
    for (const [y, m, dBefore, dTrans, dAfter, endYear, endMonth, endDay] of [
      [2026, 3, 7, 8, 9, 2026, 3, 14], // 23h transition in US
      [2026, 10, 31, 1, 2, 2026, 11, 7], // Oct 31 .. Nov 2 (special-cased below)
      [2026, 9, 26, 27, 28, 2026, 10, 3], // 23h transition in NZ
    ]) {
      const prevMonth = dTrans === 1 ? 10 : m;
      const transMonth = dTrans === 1 ? 11 : m;
      const commits = [
        createMockCommit({ timestamp: localSec(y, prevMonth, dBefore, 23, 30) }),
        createMockCommit({ timestamp: localSec(y, transMonth, dTrans, 12, 0) }),
        createMockCommit({ timestamp: localSec(y, transMonth, dAfter, 0, 30) }),
      ];
      const nowMs = new Date(endYear, endMonth - 1, endDay, 12, 0, 0, 0).getTime();
      const weeks = computeHeatmap(commits, 3, nowMs);
      const cells = weeks
        .flatMap((w) => w.days)
        .filter((c): c is NonNullable<typeof c> => c !== null);
      expect(cells).toHaveLength(21);
      expect(new Set(cells.map((c) => c.date)).size).toBe(21);
      for (const cell of cells) {
        expect(cell.timestamp).toBe(startOfLocalDay(cell.timestamp));
        expect(cell.date).toBe(formatLocalDayKey(cell.timestamp));
      }
      const total = cells.reduce((sum, c) => sum + c.count, 0);
      expect(total).toBe(3);

      const rhythmNowMs = localSec(y, transMonth, dAfter, 12, 0) * 1000;
      const rhythm = computeRhythm(commits, 10, rhythmNowMs);
      expect(rhythm.currentStreak).toBe(3);
      expect(rhythm.longestStreak).toBe(3);
      expect(rhythm.activeDaysInWindow).toBe(3);

      const lineBuckets = computeLineChanges(commits, 3, nowMs);
      for (const bucket of lineBuckets) {
        expect(bucket.timestamp).toBe(startOfLocalDay(bucket.timestamp));
      }
      expect(lineBuckets.reduce((sum, b) => sum + b.additions, 0)).toBe(60);
    }
  });

  it.skipIf(activeZone !== "America/New_York")(
    "places both 01:30 EDT and 01:30 EST commits into 2026-11-01 during fall-back overlap",
    () => {
      const first0130Edt = Math.floor(Date.UTC(2026, 10, 1, 5, 30, 0) / 1000);
      const second0130Est = Math.floor(Date.UTC(2026, 10, 1, 6, 30, 0) / 1000);
      const commits = [
        createMockCommit({ timestamp: first0130Edt, additions: 10, deletions: 2 }),
        createMockCommit({ timestamp: second0130Est, additions: 20, deletions: 3 }),
      ];

      const window = computeCommitWindow(commits);
      expect(window.commits).toBe(2);
      expect(window.activeDays).toBe(1);
      expect(window.firstDay).toBe("2026-11-01");
      expect(window.lastDay).toBe("2026-11-01");

      const weeks = computeHeatmap(commits, 2, localSec(2026, 11, 2, 12, 0) * 1000);
      const nov1 = weeks.flatMap((w) => w.days).find((d) => d !== null && d.date === "2026-11-01");
      expect(nov1?.count).toBe(2);
      expect(nov1?.additions).toBe(30);
    },
  );
});
