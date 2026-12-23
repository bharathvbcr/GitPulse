// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  describeGitExclude,
  describeRepoConfig,
  effectiveConfigEntry,
  localConfigEntry,
  scopeBadgeLabel,
  type ConfigEntry,
  type ConfigScope,
} from "./repoConfig";

const entries: ConfigEntry[] = [
  { key: "user.name", value: "global", scope: "global" },
  { key: "User.Name", value: "local-first", scope: "local" },
  { key: "user.name", value: "local-last", scope: "local" },
  { key: "user.name", value: "from -c", scope: "command" },
  { key: "fetch.prune", value: "true", scope: "system" },
];

describe("repository config lookups", () => {
  it("takes the last value in reading order, ignoring key case", () => {
    expect(effectiveConfigEntry(entries, "USER.NAME")?.value).toBe("from -c");
    expect(effectiveConfigEntry(entries, "user.email")).toBeNull();
  });

  it("reports only a local override as the local value", () => {
    expect(localConfigEntry(entries, "user.name")?.value).toBe("local-last");
    expect(localConfigEntry(entries, "fetch.prune")).toBeNull();
  });

  it.each<[ConfigScope | null, string]>([
    ["local", "local"],
    ["worktree", "worktree"],
    ["global", "global"],
    ["system", "system"],
    ["command", "command"],
    ["unknown", "other"],
    [null, "default"],
  ])("labels the %s scope %s", (scope, label) => {
    expect(scopeBadgeLabel(scope)).toBe(label);
  });

  it("counts distinct local keys for the card header", () => {
    expect(describeRepoConfig(entries)).toBe("1 local setting");
    expect(describeRepoConfig([...entries, { key: "pull.rebase", value: "true", scope: "local" }])).toBe("2 local settings");
    expect(describeRepoConfig([entries[0]!])).toBe("No local overrides");
  });

  it("counts exclude rules, not comments or blank lines", () => {
    expect(describeGitExclude("# comment\r\n\n   \n")).toBe("No local exclude rules");
    expect(describeGitExclude("  # indented comment\n*.log\n")).toBe("1 active rule");
    expect(describeGitExclude("*.log\r\nbuild/")).toBe("2 active rules");
  });
});
