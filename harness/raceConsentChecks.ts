// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { mount, unmount } from "svelte";
import CampaignsMatrixPanel from "../src/lib/components/campaigns/CampaignsMatrixPanel.svelte";

interface Tools {
  check: (name: string, assertion: () => unknown, detail?: () => unknown) => void;
  waitFor: (what: string, condition: () => unknown) => Promise<void>;
  q: <T extends Element = HTMLElement>(selector: string, root?: ParentNode) => T;
}

/**
 * A person agrees to one race, so any change to that race takes the tick away
 * and Start stays disabled until it is ticked again. The real panel, with no
 * repository open: nothing here can start anything.
 */
export async function checkRaceConsent({ check, waitFor, q }: Tools): Promise<void> {
  const target = document.createElement("div");
  document.body.append(target);
  const panel = mount(CampaignsMatrixPanel, { target, props: { active: false, initialTab: "races" } });
  const el = <T extends Element>(id: string, index = 0) =>
    q(`[data-testid="${id}"]`, target) && target.querySelectorAll<T>(`[data-testid="${id}"]`)[index]!;
  const box = () => el<HTMLInputElement>("race-consent-checkbox");
  const start = () => el<HTMLButtonElement>("race-start-btn");
  const type = (id: string, value: string, index = 0) => {
    const field = el<HTMLInputElement>(id, index);
    field.value = value;
    field.dispatchEvent(new Event("input", { bubbles: true }));
  };
  const agree = async () => {
    box().click();
    await waitFor("the tick to allow a start", () => box().checked && !start().disabled);
  };

  try {
    type("race-title-input", "Fix the bug");
    type("race-prompt-input", "Fix it cleanly");
    await waitFor("the typed text", () => el<HTMLInputElement>("race-title-input").value !== "");
    check("race consent: Start is disabled until the box is ticked", () => !box().checked && start().disabled);
    await agree();
    check("race consent: the tick allows a start", () => box().checked && !start().disabled);

    const changes: [string, () => void][] = [
      ["a candidate is added", () => el<HTMLButtonElement>("add-candidate-btn").click()],
      ["a candidate is removed", () => el<HTMLButtonElement>("remove-candidate-btn", 2).click()],
      ["a candidate's program changes", () => {
        const select = el<HTMLSelectElement>("candidate-provider-select");
        select.value = "codex";
        select.dispatchEvent(new Event("change", { bubbles: true }));
      }],
      ["a candidate's model changes", () => type("candidate-model-input", "opus")],
      ["a candidate's label changes", () => type("candidate-label-input", "Other")],
      ["the title changes", () => type("race-title-input", "Another task")],
      ["the prompt changes", () => type("race-prompt-input", "Do something else")],
    ];
    for (const [what, change] of changes) {
      change();
      await waitFor(`the tick to go when ${what}`, () => !box().checked);
      check(`race consent: gone, and Start disabled, when ${what}`, () => !box().checked && start().disabled);
      await agree();
    }

    type("race-prompt-input", "Changed");
    await waitFor("the tick to go", () => !box().checked);
    type("race-prompt-input", "Do something else");
    await waitFor("the old text", () => el<HTMLTextAreaElement>("race-prompt-input").value === "Do something else");
    check("race consent: changing the text back does not bring the tick back", () => !box().checked && start().disabled);
  } finally {
    await unmount(panel);
    target.remove();
  }
}
