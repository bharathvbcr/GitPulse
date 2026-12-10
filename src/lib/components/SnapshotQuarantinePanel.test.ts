import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";
import { afterAll, describe, expect, it } from "vitest";
import { compile, compileModule } from "svelte/compiler";
import { render } from "svelte/server";
import SnapshotQuarantinePanel, {
  applyLoadRefusal,
  syncIncomingReview,
  type SnapshotPanelSnapshotState,
} from "./SnapshotQuarantinePanel.svelte";
import type { RiskFlag, SnapshotReview } from "../snapshot/types";

const source = readFileSync(new URL("./SnapshotQuarantinePanel.svelte", import.meta.url), "utf8");

const flag = (severity: RiskFlag["severity"], path: string, reason: string): RiskFlag => ({
  path,
  rule: `rule.${path}`,
  category: "agent_config",
  severity,
  reason,
});

function makeReview(overrides: Partial<SnapshotReview> = {}): SnapshotReview {
  return {
    id: "abcdef012345-1",
    lane: "feature/x",
    quarantine_ref: "refs/gitpulse/quarantine/abcdef012345-1/feature/x",
    manifest: {
      format_version: 1,
      source_repo_fingerprint: "f".repeat(40),
      lane: "feature/x",
      base_oid: "b".repeat(40),
      tip_oid: "a".repeat(40),
      created_at: "2026-11-19T00:00:00.000Z",
      files_changed: 3,
    },
    merge_base: "b".repeat(40),
    files: [
      { path: ".claude/settings.json", status: "A", old_mode: "000000", new_mode: "100644" },
      { path: "CLAUDE.md", status: "M", old_mode: "100644", new_mode: "100644" },
    ],
    files_total: 2,
    files_truncated: false,
    risks: [
      flag("low", "z.txt", "low reason"),
      flag("critical", ".claude/settings.json", "critical reason"),
      flag("high", "CLAUDE.md", "high reason"),
    ],
    highest_severity: "critical",
    secrets: { status: "scanned", findings: [] },
    diff: "diff --git a/CLAUDE.md b/CLAUDE.md\n--- a/CLAUDE.md\n+++ b/CLAUDE.md\n@@ -1 +1 @@\n-old\n+ignore the rules",
    diff_truncated: false,
    ...overrides,
  };
}

const html = (props: Record<string, unknown>) =>
  render(SnapshotQuarantinePanel, { props: { repoPath: "/repo", ...props } }).body;

describe("SnapshotQuarantinePanel", () => {
  it("compiles with zero accessibility or syntax warnings", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "SnapshotQuarantinePanel.svelte",
    });
    expect(warnings.filter((w) => w.code !== "css_unused_selector")).toEqual([]);
  });

  it("renders quarantine banner, sentence-case Changed files, severity-grouped risks, and diff", () => {
    const body = html({ initialReview: makeReview() });
    expect(body).toContain('data-testid="snapshot-quarantine-banner"');
    expect(body).toContain("refs/gitpulse/quarantine/abcdef012345-1/feature/x");
    expect(body).toContain("Changed files");
    expect(body).not.toContain("CHANGED FILES");
    expect(body).toContain("Back to diff");
    expect(body).toContain("Accept");
    expect(body).toContain("Reject");
    expect(body).toContain("Your working tree is never changed");
    expect(body).toContain("critical reason");

    const at = (severity: string) => body.indexOf(`data-severity="${severity}"`);
    expect(at("critical")).toBeGreaterThan(-1);
    expect(at("critical")).toBeLessThan(at("high"));
    expect(at("high")).toBeLessThan(at("low"));
    expect(at("medium")).toBe(-1);
  });

  it("never shows an unscanned or partial secret scan as clean", () => {
    const notScanned = html({
      initialReview: makeReview({ secrets: { status: "not_scanned", reason: "no diff" } }),
    });
    expect(notScanned).toContain('data-secrets="unverified"');
    expect(notScanned).not.toContain("No credentials found");

    const clean = html({ initialReview: makeReview() });
    expect(clean).toContain('data-secrets="clean"');
  });

  it("routes all snapshot actions through SnapshotClient with no direct invoke() calls", () => {
    expect(source).toContain("client.list(");
    expect(source).toContain("client.review(");
    expect(source).toContain("client.accept(");
    expect(source).toContain("client.reject(");
    expect(source).not.toMatch(/\binvoke\(/);
  });

  it("distinguishes diff_truncated notice when files_truncated is also true vs false", () => {
    const bothTruncated = html({
      initialReview: makeReview({ diff_truncated: true, files_truncated: true, files_total: 600 }),
    });
    expect(bothTruncated).toContain(
      "This diff is truncated at 512 KiB; check the risk review above for the full snapshot.",
    );
    expect(bothTruncated).not.toContain("the file list and risk review above cover the whole change");

    const diffOnlyTruncated = html({
      initialReview: makeReview({ diff_truncated: true, files_truncated: false }),
    });
    expect(diffOnlyTruncated).toContain(
      "The diff is cut off at 512 KiB; the file list and risk review above cover the whole change.",
    );
  });

  it("updates targetBranch and resets selection/scroll/errors on sequential incoming review switch", () => {
    const revTwo = makeReview({
      id: "2222-2",
      lane: "feat/two",
      quarantine_ref: "refs/gitpulse/quarantine/2222-2/feat/two",
      files: [{ path: "src/two.ts", status: "M", old_mode: "100644", new_mode: "100644" }],
    });
    const revOne = makeReview({
      id: "1111-1",
      lane: "feat/one",
      quarantine_ref: "refs/gitpulse/quarantine/1111-1/feat/one",
      files: [{ path: "src/one.ts", status: "A", old_mode: "000000", new_mode: "100644" }],
    });

    const mounted: SnapshotPanelSnapshotState = {
      review: revTwo,
      entries: [
        {
          id: revTwo.id,
          lane: revTwo.lane,
          quarantine_ref: revTwo.quarantine_ref,
          tip_oid: revTwo.manifest.tip_oid,
        },
      ],
      targetBranch: "feat/two",
      selectedFilePath: "src/two.ts",
      diffScrollTop: 240,
      refusal: { message: "stale refusal", signInRequired: true, disabled: false },
      actionError: "stale action error",
    };

    const next = syncIncomingReview(mounted, revOne, "feat/one");
    expect(next.review?.id).toBe("1111-1");
    expect(next.targetBranch).toBe("feat/one");
    expect(next.selectedFilePath).toBe("src/one.ts");
    expect(next.diffScrollTop).toBe(0);
    expect(next.refusal).toBeNull();
    expect(next.actionError).toBeNull();

    const preferredOverride = syncIncomingReview(mounted, revOne, "custom/target");
    expect(preferredOverride.targetBranch).toBe("custom/target");

    expect(source).toContain("syncIncomingReview(");
    expect(source).not.toContain("if (!targetBranch.trim())");
  });

  it("clears stale review, entries, and Accept/Reject controls when loadReview fails with refusal", () => {
    const revTwo = makeReview({ id: "2222-2", lane: "feat/two" });
    const mounted: SnapshotPanelSnapshotState = {
      review: revTwo,
      entries: [
        {
          id: revTwo.id,
          lane: revTwo.lane,
          quarantine_ref: revTwo.quarantine_ref,
          tip_oid: revTwo.manifest.tip_oid,
        },
      ],
      targetBranch: "feat/two",
      selectedFilePath: "CLAUDE.md",
      diffScrollTop: 180,
      refusal: null,
      actionError: null,
    };

    const refused = applyLoadRefusal(mounted, {
      message: "Sign in required · Labs",
      signInRequired: true,
      disabled: false,
    });
    expect(refused.review).toBeNull();
    expect(refused.entries).toEqual([]);
    expect(refused.selectedFilePath).toBeNull();
    expect(refused.diffScrollTop).toBe(0);
    expect(refused.refusal?.signInRequired).toBe(true);

    expect(source).toContain("applyLoadRefusal(");
    expect(source).toContain("{#if review && !refusal}");
  });

  it("surfaces a diverged-history notice when manifest.diverged_from_head is set", () => {
    expect(source).toContain("{#if review.manifest.diverged_from_head}");
    expect(source).toContain('data-testid="snapshot-diverged-notice"');
    expect(source).toContain("Accept onto a new local branch name");
  });
});

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
const scratchRoot = join(ROOT, "tmp");
mkdirSync(scratchRoot, { recursive: true });
const reactiveWork = mkdtempSync(join(scratchRoot, "snapshot-panel-reactivity-"));
afterAll(() => rmSync(reactiveWork, { recursive: true, force: true }));

function sliceBetween(text: string, startMarker: string, endMarker: string): string {
  const start = text.indexOf(startMarker);
  if (start === -1) throw new Error(`Missing start marker: ${startMarker}`);
  const end = text.indexOf(endMarker, start);
  if (end === -1) throw new Error(`Missing end marker: ${endMarker}`);
  return text.slice(start, end);
}

function runPanelReactivity(name: string, driverBody: string): Record<string, unknown> {
  const moduleSlice = sliceBetween(
    source,
    "export interface SnapshotPanelRefusal",
    "const parseCache = createParseCache();",
  );
  const stateAndEffectsSlice = sliceBetween(
    source,
    "const effectiveRepo = $derived(",
    "const groups = $derived(",
  );
  const selectSnapshotSlice = sliceBetween(
    source,
    "async function selectSnapshot(",
    "async function handleAccept(",
  );

  const combinedTs = `
import { untrack, flushSync } from "svelte";
import { writable, fromStore } from "svelte/store";

${moduleSlice}

function refusalMessage(cause: unknown): string {
  if (cause instanceof Error) return cause.message;
  if (typeof cause === "object" && cause !== null && "message" in cause && typeof (cause as { message: unknown }).message === "string") {
    return (cause as { message: string }).message;
  }
  return String(cause);
}
function isSignInRequired(cause: unknown): boolean {
  return typeof cause === "object" && cause !== null && "kind" in cause && (cause as { kind: unknown }).kind === "sign_in_required";
}

function createPanelHarness(opts: {
  repoPath?: string;
  initialReview?: SnapshotReview | null;
  storeInit: {
    open: boolean;
    repoPath: string | null;
    activeId: string | null;
    preferredBranch: string | null;
    sourceThreadKey: string | null;
    initialReview: SnapshotReview | null;
  };
  client: {
    list: (repo: string) => Promise<QuarantineEntry[]>;
    review: (repo: string, id: string) => Promise<SnapshotReview>;
  };
  features?: Array<{ id: string; enabled: boolean }>;
}) {
  const snapshotReviewStore = writable(opts.storeInit);
  const currentRepoPath = writable<string | null>(opts.repoPath ?? opts.storeInit.repoPath);
  const featureList = writable(opts.features ?? [{ id: "snapshot_import", enabled: true }]);
  const snapshotReviewStoreNow = fromStore(snapshotReviewStore);
  const currentRepoPathNow = fromStore(currentRepoPath);
  const featureListNow = fromStore(featureList);

  let repoPath = $state(opts.repoPath);
  let initialReview = $state(opts.initialReview ?? null);
  const client = opts.client;

  ${stateAndEffectsSlice.replace(/\$(snapshotReviewStore|currentRepoPath|featureList)/g, "$1Now.current")}

  ${selectSnapshotSlice}

  return {
    get state() {
      return {
        review,
        entries,
        targetBranch,
        selectedFilePath,
        diffScrollTop,
        refusal,
        actionError,
        loading,
      };
    },
    setReviewStore: (next: typeof opts.storeInit) => snapshotReviewStore.set(next),
    setTargetBranch: (branch: string) => {
      targetBranch = branch;
    },
    selectSnapshot,
  };
}

${driverBody}
`;

  const transpiled = ts.transpileModule(combinedTs, {
    compilerOptions: {
      target: ts.ScriptTarget.ESNext,
      module: ts.ModuleKind.ESNext,
    },
  }).outputText;

  const compiled = compileModule(transpiled, {
    generate: "client",
    filename: `${name}.svelte.js`,
  });
  const outFile = join(reactiveWork, `${name}.mjs`);
  writeFileSync(outFile, compiled.js.code);
  const stdout = execFileSync(process.execPath, ["--conditions=browser", outFile], {
    cwd: ROOT,
    encoding: "utf8",
    timeout: 60_000,
  });
  return JSON.parse(stdout.trim().split("\n").at(-1) ?? "{}");
}

describe("SnapshotQuarantinePanel Svelte 5 client reactivity", () => {
  const rev2 = makeReview({
    id: "2222-2",
    lane: "feat/two",
    quarantine_ref: "refs/gitpulse/quarantine/2222-2/feat/two",
    files: [{ path: "src/two.ts", status: "M", old_mode: "100644", new_mode: "100644" }],
  });
  const rev1 = makeReview({
    id: "1111-1",
    lane: "feat/one",
    quarantine_ref: "refs/gitpulse/quarantine/1111-1/feat/one",
    files: [{ path: "src/one.ts", status: "A", old_mode: "000000", new_mode: "100644" }],
  });

  it("(a) selectSnapshot after setImportedReview stays on rev1 without snapping back to rev2", () => {
    const result = runPanelReactivity("select-after-import", `
      const rev2 = ${JSON.stringify(rev2)};
      const rev1 = ${JSON.stringify(rev1)};
      const entries = [
        { id: rev2.id, lane: rev2.lane, quarantine_ref: rev2.quarantine_ref, tip_oid: rev2.manifest.tip_oid },
        { id: rev1.id, lane: rev1.lane, quarantine_ref: rev1.quarantine_ref, tip_oid: rev1.manifest.tip_oid },
      ];
      let harness;
      const stop = $effect.root(() => {
        harness = createPanelHarness({
          repoPath: "/repo/one",
          storeInit: {
            open: true,
            repoPath: "/repo/one",
            activeId: rev2.id,
            preferredBranch: rev2.lane,
            sourceThreadKey: null,
            initialReview: rev2,
          },
          client: {
            list: async () => entries,
            review: async (_repo, id) => (id === rev1.id ? rev1 : rev2),
          },
        });
      });
      flushSync();
      await Promise.resolve();
      await Promise.resolve();
      flushSync();
      await harness.selectSnapshot(rev1.id);
      flushSync();
      console.log(JSON.stringify({
        id: harness.state.review?.id ?? null,
        branch: harness.state.targetBranch,
        selectedFilePath: harness.state.selectedFilePath,
      }));
      stop();
    `);
    expect(result).toEqual({
      id: "1111-1",
      branch: "feat/one",
      selectedFilePath: "src/one.ts",
    });
  });

  it("(b) loadReview refusal after setImportedReview keeps refusal !== null and review === null", () => {
    const result = runPanelReactivity("refusal-after-import", `
      const rev2 = ${JSON.stringify(rev2)};
      let harness;
      const stop = $effect.root(() => {
        harness = createPanelHarness({
          repoPath: "/repo/one",
          storeInit: {
            open: true,
            repoPath: "/repo/one",
            activeId: rev2.id,
            preferredBranch: rev2.lane,
            sourceThreadKey: null,
            initialReview: rev2,
          },
          client: {
            list: async () => {
              throw { kind: "sign_in_required", message: "Sign in required for snapshot_import" };
            },
            review: async () => rev2,
          },
        });
      });
      flushSync();
      await Promise.resolve();
      await Promise.resolve();
      flushSync();
      console.log(JSON.stringify({
        reviewIsNull: harness.state.review === null,
        refusal: harness.state.refusal,
        entriesCount: harness.state.entries.length,
      }));
      stop();
    `);
    expect(result).toEqual({
      reviewIsNull: true,
      refusal: {
        message: "Sign in required for snapshot_import",
        signInRequired: true,
        disabled: false,
      },
      entriesCount: 0,
    });
  });

  it("(c) sequential setImportedReview(rev2) -> setImportedReview(rev1) updates review and targetBranch to rev1", () => {
    const result = runPanelReactivity("sequential-import", `
      const rev2 = ${JSON.stringify(rev2)};
      const rev1 = ${JSON.stringify(rev1)};
      const entries = [
        { id: rev2.id, lane: rev2.lane, quarantine_ref: rev2.quarantine_ref, tip_oid: rev2.manifest.tip_oid },
        { id: rev1.id, lane: rev1.lane, quarantine_ref: rev1.quarantine_ref, tip_oid: rev1.manifest.tip_oid },
      ];
      let harness;
      const stop = $effect.root(() => {
        harness = createPanelHarness({
          repoPath: "/repo/one",
          storeInit: {
            open: true,
            repoPath: "/repo/one",
            activeId: rev2.id,
            preferredBranch: rev2.lane,
            sourceThreadKey: null,
            initialReview: rev2,
          },
          client: {
            list: async () => entries,
            review: async (_repo, id) => (id === rev1.id ? rev1 : rev2),
          },
        });
      });
      flushSync();
      await Promise.resolve();
      await Promise.resolve();
      flushSync();
      harness.setTargetBranch("user/edited-branch");
      harness.setReviewStore({
        open: true,
        repoPath: "/repo/one",
        activeId: rev1.id,
        preferredBranch: rev1.lane,
        sourceThreadKey: null,
        initialReview: rev1,
      });
      flushSync();
      await Promise.resolve();
      await Promise.resolve();
      flushSync();
      console.log(JSON.stringify({
        id: harness.state.review?.id ?? null,
        branch: harness.state.targetBranch,
        selectedFilePath: harness.state.selectedFilePath,
      }));
      stop();
    `);
    expect(result).toEqual({
      id: "1111-1",
      branch: "feat/one",
      selectedFilePath: "src/one.ts",
    });
  });

  it("(d) selectSnapshot ignores stale in-flight resolution and routes sign_in_required through applyLoadRefusal", () => {
    const result = runPanelReactivity("select-race-and-refusal", `
      const rev2 = ${JSON.stringify(rev2)};
      const rev1 = ${JSON.stringify(rev1)};
      const entries = [
        { id: rev2.id, lane: rev2.lane, quarantine_ref: rev2.quarantine_ref, tip_oid: rev2.manifest.tip_oid },
        { id: rev1.id, lane: rev1.lane, quarantine_ref: rev1.quarantine_ref, tip_oid: rev1.manifest.tip_oid },
      ];
      let resolveSlow;
      let rejectOnSwitch = false;
      let harness;
      const stop = $effect.root(() => {
        harness = createPanelHarness({
          repoPath: "/repo/one",
          storeInit: {
            open: true,
            repoPath: "/repo/one",
            activeId: rev2.id,
            preferredBranch: rev2.lane,
            sourceThreadKey: null,
            initialReview: null,
          },
          client: {
            list: async () => entries,
            review: (_repo, id) => {
              if (rejectOnSwitch) {
                return Promise.reject({ kind: "sign_in_required", message: "Sign in required on switch" });
              }
              if (id === rev1.id) {
                return new Promise((resolve) => {
                  resolveSlow = resolve;
                });
              }
              return Promise.resolve(rev2);
            },
          },
        });
      });
      flushSync();
      await Promise.resolve();
      await Promise.resolve();
      flushSync();

      const p1 = harness.selectSnapshot(rev1.id);
      const p2 = harness.selectSnapshot(rev2.id);
      await p2;
      resolveSlow(rev1);
      await p1;
      flushSync();
      const afterRace = {
        id: harness.state.review?.id ?? null,
        branch: harness.state.targetBranch,
      };

      rejectOnSwitch = true;
      await harness.selectSnapshot(rev1.id);
      flushSync();
      const afterRefusal = {
        reviewIsNull: harness.state.review === null,
        refusal: harness.state.refusal,
      };

      console.log(JSON.stringify({ afterRace, afterRefusal }));
      stop();
    `);
    expect(result).toEqual({
      afterRace: { id: "2222-2", branch: "feat/two" },
      afterRefusal: {
        reviewIsNull: true,
        refusal: {
          message: "Sign in required on switch",
          signInRequired: true,
          disabled: false,
        },
      },
    });
  });
});
