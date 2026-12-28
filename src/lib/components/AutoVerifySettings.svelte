<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /** Settings -> Agents: the switch for checking finished tasks automatically. */
  import { explainError } from "../workbench/client";
  import { AUTO_VERIFY_QUESTION, autoVerifyStatus, saveAutoVerify, type AutoVerifyView } from "../workbench/autoVerify";
  import AutoVerifyQuestion from "./AutoVerifyQuestion.svelte";
  import SettingToggle from "./SettingToggle.svelte";

  let { active = true }: { active?: boolean } = $props();
  let view = $state<AutoVerifyView | null>(null);
  let busy = $state(false);
  let error = $state("");
  /** The switch was turned on while that would be a yes to Claude. */
  let asking = $state(false);

  async function load() {
    try { view = await autoVerifyStatus(); error = ""; }
    catch (cause) { view = null; error = `Couldn't read this setting. ${explainError(cause)}`; }
  }
  async function toggle(next: boolean) {
    if (busy || !view) return;
    if (next && view.answer !== true) {
      // Not knowing whether there is a question is asked about again first.
      if (view.ask === null) await load();
      if (!view) return;
      // Turning it on must not stand for an answer to a question not shown.
      if (view.ask === null) { error = "Couldn't read which model Manvi uses, so it was not turned on. Try again."; return; }
      if (view.ask) { asking = true; return; }
    }
    busy = true; error = ""; asking = false;
    try { view = await saveAutoVerify(next); }
    catch (cause) { error = `Couldn't save this setting. ${explainError(cause)}`; }
    finally { busy = false; }
  }
  function answered() {
    asking = false;
    void load();
  }
  $effect(() => {
    if (active) void load();
  });
</script>

<div class="flex flex-col gap-2" data-testid="auto-verify-settings">
  <SettingToggle
    label="Verify finished tasks automatically"
    description="Manvi checks a task an agent reports done against its acceptance criteria. Verify on a task still works while this is off."
    checked={view?.state === "send"}
    disabled={busy || view === null}
    onchange={(next) => void toggle(next)}
  />
  {#if view && (asking || view.state === "ask")}
    <AutoVerifyQuestion onanswered={answered} />
  {:else if view?.state === "unreadable"}
    <p class="text-textMuted text-micro" role="status">Couldn't read which model Manvi uses, so nothing is sent.</p>
  {:else if view?.state === "busy"}
    <p class="text-textMuted text-micro" role="status">This machine is too busy to read which model Manvi uses, so nothing is sent yet.</p>
    <button type="button" class="gp-btn self-start" data-size="sm" data-testid="auto-verify-busy-keep-off" disabled={busy} onclick={() => void toggle(false)}>{AUTO_VERIFY_QUESTION.keepOff}</button>
  {/if}
  {#if error}<p class="text-micro" role="alert">{error}</p>{/if}
</div>
