// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Keeps the margin's marks in step with the text. Call it while a component is being set up. */

import { untrack } from "svelte";
import type { BlameLine } from "../types";
import { blameRuns, changeMarks, type BlameRun, type ChangeMark } from "./marginModel";
import {
  blamePlan,
  comparePlan,
  createPacer,
  latestRead,
  NOTE_TOO_LARGE,
  readBlame,
  readVersion,
  type Answer,
  type MarginSubject,
  type Plan,
  type VersionAt,
} from "./marginReads";

const READING = "Reading the committed version…";
const APART = "Part of this file differs too much from the committed version to line up, so ";

export interface MarginInput {
  subject: MarginSubject;
  /**
   * What stands for the committed version staying the same: the branch's tip,
   * or the repository's content revision when no tip is known. A change of it
   * reads again; a status poll that moves nothing does not.
   */
  version: string;
  /** The whole text on screen, split into lines. */
  lines: readonly string[];
  wantChanges: boolean;
  wantBlame: boolean;
}

interface Track<V, M> {
  /** The marks, or null while there are none to draw. */
  readonly marks: M | null;
  /** Why there are none, or what to know about them. */
  readonly note: string | null;
  readonly source: V | null;
  /** The last read failed, so asking again may help. */
  readonly failed: boolean;
  /** The first answer is still on its way. */
  readonly pending: boolean;
  retry(): void;
}

/**
 * One committed version followed by the marks it gives the current text.
 * `plan` is null while nobody looks, and then nothing is read or compared.
 */
function follow<V, M>(
  plan: () => Plan | null,
  version: () => string,
  lines: () => readonly string[],
  read: (at: VersionAt) => Promise<Answer<V>>,
  empty: V,
  compare: (source: V, lines: readonly string[]) => { marks: M; exact: boolean } | null,
  notExact: string,
): Track<V, M> {
  let source = $state.raw<V | null>(null);
  let sourceNote = $state<string | null>(null);
  let marks = $state.raw<M | null>(null);
  let marksNote = $state<string | null>(null);
  let failed = $state(false);
  let attempt = $state(0);
  let shownFor = "";
  let compared: V | null = null;

  const reader = latestRead(read, (answer) => {
    source = answer.value;
    sourceNote = answer.note;
    failed = answer.value === null && answer.failed === true;
  });
  const pacer = createPacer();

  // A string, so that an unchanged plan does not read again however often its inputs are republished.
  const planKey = $derived(JSON.stringify(plan()));
  const asked = $derived(`${planKey}\0${version()}\0${attempt}`);

  $effect(() => {
    void asked;
    const now = JSON.parse(planKey) as Plan | null;
    untrack(() => {
      failed = false;
      if (planKey !== shownFor) {
        // Another file or version: what was read before says nothing about it.
        shownFor = planKey;
        source = null;
        sourceNote = null;
      }
      if (now?.kind === "read") {
        if (source === null) sourceNote = READING;
        reader.ask(now.at);
        return;
      }
      reader.cancel();
      source = now?.kind === "empty" ? empty : null;
      sourceNote = now?.kind === "none" ? now.note : null;
    });
  });

  $effect(() => {
    const from = source;
    const text = lines();
    untrack(() => {
      if (from === null) {
        pacer.cancel();
        compared = null;
        marks = null;
        marksNote = null;
        return;
      }
      const work = () => {
        compared = from;
        const result = compare(from, text);
        marks = result?.marks ?? null;
        marksNote = result === null ? NOTE_TOO_LARGE : result.exact ? null : notExact;
      };
      // Only typing may lag behind; a new file or a new answer is drawn at once.
      if (compared === from) pacer.run(text.length, work);
      else {
        pacer.cancel();
        work();
      }
    });
  });

  $effect(() => () => {
    reader.cancel();
    pacer.cancel();
  });

  return {
    get marks() {
      return marks;
    },
    get note() {
      return sourceNote ?? marksNote;
    },
    get source() {
      return source;
    },
    get failed() {
      return failed;
    },
    get pending() {
      return sourceNote === READING;
    },
    retry() {
      attempt += 1;
    },
  };
}

export interface MarginState {
  readonly changes: Track<readonly string[], ChangeMark[]>;
  readonly blame: Track<readonly BlameLine[], BlameRun[]>;
}

export function createMarginState(input: () => MarginInput): MarginState {
  const changes = follow<readonly string[], ChangeMark[]>(
    () => (input().wantChanges ? comparePlan(input().subject) : null),
    () => input().version,
    () => input().lines,
    readVersion,
    [],
    changeMarks,
    `${APART}all of that part is marked as changed.`,
  );
  const blame = follow<readonly BlameLine[], BlameRun[]>(
    () => (input().wantBlame ? blamePlan(input().subject) : null),
    () => input().version,
    () => input().lines,
    readBlame,
    [],
    (source, lines) => {
      const result = blameRuns(source, lines);
      return result && { marks: result.runs, exact: result.exact };
    },
    `${APART}that part has no blame.`,
  );
  return { changes, blame };
}
