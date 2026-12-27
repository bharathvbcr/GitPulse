// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The rail's order: threads grouped by where they run, each followed by the
 * threads it delegated.
 *
 * A delegated thread works in a worktree of its own, whose folder has another
 * name, so grouping it by folder would put it under a heading the reader does
 * not connect with the thread that started it. It is listed under its parent
 * instead, in the parent's group. A family is placed by its most urgent
 * member: a child waiting for an answer brings its parent up with it.
 */
import { STATUS_LABEL, STATUS_PRIORITY, targetLabel, type ThreadRecord, type ThreadStatus } from "./threads";

export interface RailRow {
  readonly record: ThreadRecord;
  readonly child: boolean;
}

export interface RailGroup {
  readonly label: string;
  readonly ssh: boolean;
  readonly rows: readonly RailRow[];
}

export function railGroups(
  records: readonly ThreadRecord[],
  statusOf: (record: ThreadRecord) => ThreadStatus,
  query = "",
): RailGroup[] {
  const tokens = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  const byKey = new Map(records.map((r) => [r.key, r]));
  // Each status once, not once per comparison.
  const status = new Map(records.map((r) => [r.key, statusOf(r)]));
  const rank = (r: ThreadRecord) => STATUS_PRIORITY.indexOf(status.get(r.key)!);
  // A child whose parent left the list stands on its own.
  const parentOf = (r: ThreadRecord) => (r.parentKey && r.parentKey !== r.key ? byKey.get(r.parentKey) : undefined);
  const matches = (r: ThreadRecord) => {
    if (tokens.length === 0) return true;
    const haystack = `${r.title} ${targetLabel(r.target)} ${STATUS_LABEL[status.get(r.key)!]}`.toLowerCase();
    return tokens.every((token) => haystack.includes(token));
  };

  const families = new Map<string, { head: ThreadRecord; children: ThreadRecord[] }>();
  for (const record of records) {
    if (!matches(record)) continue;
    const parent = parentOf(record);
    const head = parent ?? record;
    // A matching child brings its parent along, so it is never shown out of context.
    const family = families.get(head.key) ?? { head, children: [] };
    if (parent) family.children.push(record);
    families.set(head.key, family);
  }

  const groups = new Map<string, { label: string; ssh: boolean; families: { head: ThreadRecord; children: ThreadRecord[] }[] }>();
  for (const family of families.values()) {
    const label = targetLabel(family.head.target);
    const ssh = family.head.target.kind === "ssh";
    const key = `${ssh ? "ssh" : "local"}:${label}`;
    const group = groups.get(key) ?? { label, ssh, families: [] };
    group.families.push(family);
    groups.set(key, group);
  }

  const byUrgency = (a: ThreadRecord, b: ThreadRecord) => rank(a) - rank(b) || b.lastActivityAt - a.lastActivityAt;
  const lead = (f: { head: ThreadRecord; children: ThreadRecord[] }) => {
    const all = [f.head, ...f.children];
    return { rank: Math.min(...all.map(rank)), at: Math.max(...all.map((r) => r.lastActivityAt)) };
  };
  return [...groups.values()].map((group) => {
    const ordered = group.families
      .map((family) => ({ family, ...lead(family) }))
      .sort((a, b) => a.rank - b.rank || b.at - a.at);
    return {
      label: group.label,
      ssh: group.ssh,
      rows: ordered.flatMap(({ family }) => [
        { record: family.head, child: false },
        ...[...family.children].sort(byUrgency).map((record) => ({ record, child: true })),
      ]),
    };
  });
}
