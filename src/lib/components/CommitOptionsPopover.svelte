<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The commit choices most commits leave alone: hooks, sign-off, signing and
   * which agent session gets the credit. The composer owns every value and
   * shows a chip for each one that differs from Git's own behaviour, so
   * closing this panel never hides a choice that is in effect.
   */
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { popover, popoverExit, restoreFocusTo, type PopoverOptions } from "../ui/popover";
  import { sessionDisplayLabel, type ResolvedCommitSession } from "../commit/sessionAttribution";
  import Checkbox from "./Checkbox.svelte";

  let {
    id,
    anchor,
    skipHooks,
    signOff,
    signing,
    attribution,
    chips,
    onSkipHooks,
    onSignOff,
    onSigning,
    onSession,
    onClose,
  }: {
    id: string;
    /** The button that opens this panel; a press on it is not an outside press. */
    anchor: HTMLElement | null;
    skipHooks: boolean;
    signOff: boolean;
    signing: "git" | "sign" | "unsigned";
    attribution: ResolvedCommitSession;
    /** Changes with the composer's chip row, which moves the button this panel hangs from. */
    chips: string;
    onSkipHooks: (next: boolean) => void;
    onSignOff: (next: boolean) => void;
    onSigning: (next: "git" | "sign" | "unsigned") => void;
    onSession: (sessionId: string) => void;
    onClose: () => void;
  } = $props();

  const dismissal = $derived<PopoverOptions>({
    anchor: { kind: "element", element: anchor, gap: 6, place: "above", align: "end" },
    estimate: { width: 288, height: 260 },
    inset: 8,
    revision: `${attribution.ambiguous}:${attribution.candidates.length}:${chips}`,
    dismiss: {
      // This composer's own panel and buttons: another mounted composer's are outside.
      inside: `[data-commit-options="${id}"], [data-commit-options-trigger="${id}"]`,
      pointer: "pointerdown",
      escape: "capture",
      scroll: true,
      resize: true,
    },
    dialogKeyboard: true,
    onDismiss: (reason) => {
      onClose();
      if (reason === "escape") restoreFocusTo(anchor);
    },
  });
</script>

<div
  use:portal={"body"}
  use:popover={dismissal}
  out:popoverExit
  {id}
  data-commit-options={id}
  data-testid="commit-options"
  class="gp-menu gp-pop gp-scroll fixed flex w-72 max-w-[calc(100vw-16px)] max-h-[calc(100vh-16px)] flex-col gap-1 overflow-y-auto p-3 font-sans"
  style="z-index: {LAYERS.MENU}"
  role="dialog"
  aria-label="Commit options"
>
  <Checkbox
    label="Skip hooks"
    ariaLabel="Skip Git hooks (--no-verify)"
    description="Bypass the pre-commit and commit-msg hooks. Resets after this commit."
    checked={skipHooks}
    onchange={onSkipHooks}
  />
  <Checkbox
    label="Sign off"
    ariaLabel="Add a Signed-off-by trailer (--signoff)"
    description="Add a Signed-off-by trailer. Stays on until you turn it off or switch repository."
    checked={signOff}
    onchange={onSignOff}
  />
  <label class="flex flex-col gap-1 py-1.5">
    <span class="text-meta font-medium text-textPrimary">Signature</span>
    <select
      aria-label="Commit signing"
      title="Whether to sign this commit with your Git signing key. Resets after commit."
      data-testid="commit-signing"
      class="gp-select w-full min-w-0"
      value={signing}
      onchange={(e) => {
        const next = e.currentTarget.value;
        onSigning(next === "sign" || next === "unsigned" ? next : "git");
      }}
    >
      <option value="git">Git default</option>
      <option value="sign">Sign this commit</option>
      <option value="unsigned">Don't sign this commit</option>
    </select>
  </label>
  <label class="flex flex-col gap-1 py-1.5">
    <span class="text-meta font-medium text-textPrimary">Agent session</span>
    <select
      aria-label="Commit session attribution"
      title="The agent session this commit is recorded against"
      data-testid="commit-session-picker"
      class="gp-select w-full min-w-0"
      value={attribution.selectedSession?.sessionId ?? "unattributed"}
      onchange={(e) => onSession(e.currentTarget.value)}
    >
      <option value="unattributed">
        {attribution.ambiguous ? "Unattributed (ambiguous)" : "Unattributed"}
      </option>
      {#each attribution.candidates as candidate (candidate.sessionId)}
        <option value={candidate.sessionId}>
          {sessionDisplayLabel(candidate)}
        </option>
      {/each}
    </select>
    {#if attribution.ambiguous}
      <span class="text-micro text-warn">
        Several agent sessions are running in this checkout. Pick one, or leave the commit unattributed.
      </span>
    {/if}
  </label>
</div>
