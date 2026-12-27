// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { expect, it } from "vitest";
import { historyPanels, keepHistoryPanels, setHistoryPanel } from "./panels";

it("remembers each group's panel and forgets a closed group's", () => {
  setHistoryPanel("1", true);
  setHistoryPanel("2", true);
  const before = get(historyPanels);
  setHistoryPanel("2", true);
  keepHistoryPanels(["1", "2", "3"]);
  expect(get(historyPanels)).toBe(before);
  keepHistoryPanels(["1"]);
  expect([...get(historyPanels)]).toEqual(["1"]);
  setHistoryPanel("1", false);
  expect(get(historyPanels).size).toBe(0);
});
