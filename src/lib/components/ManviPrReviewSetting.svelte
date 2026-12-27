<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Whether pull requests offer a review by Manvi (`manvi_pr_review` in
   * `tools.json`). Off unless the file says otherwise. Turning it on sends
   * nothing: it adds a button, and each review is confirmed.
   */
  import { untrack } from "svelte";
  import { settingRestriction } from "../enterprise/restrictions";
  import { enterprisePolicyStore, loadEnterprisePolicy } from "../stores/enterprisePolicyStore";
  import { getToolConfig, saveToolConfig, type ToolConfigView } from "../tools/externalTools";
  import { formatError } from "../ui/formatError";
  import SettingToggle from "./SettingToggle.svelte";

  let { active = true }: { active?: boolean } = $props();

  let view = $state<ToolConfigView | null>(null);
  let busy = $state(false);
  let error = $state("");
  const managed = $derived(settingRestriction($enterprisePolicyStore.status, "manvi_pr_review"));

  // Read again each time the section is opened: the file can be edited by hand.
  $effect(() => {
    if (!active) return;
    untrack(() => void loadEnterprisePolicy());
    let current = true;
    getToolConfig().then(
      (read) => {
        if (current) view = read;
      },
      (err) => {
        if (current) error = formatError(err);
      },
    );
    return () => {
      current = false;
    };
  });

  async function choose(next: boolean) {
    if (!view) return;
    const base = view.config;
    busy = true;
    error = "";
    try {
      view = await saveToolConfig({ ...base, manvi_pr_review: next }, base);
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div>
  <SettingToggle
    label="Review pull requests with Manvi"
    disabled={busy || !view || managed !== ""}
    checked={view?.config?.manvi_pr_review === true}
    onchange={(next) => void choose(next)}
  />
  <p class="text-textMuted text-micro leading-snug mt-1">
    Off by default. Adds a button to pull requests. Each review sends the changes to the model Manvi uses, and with a
    Claude model it uses paid credits. Waylode asks Manvi to stop at $0.50 and asks you before every review.
  </p>
  {#if managed}
    <p class="text-textMuted text-micro mt-1" data-testid="manvi-pr-review-managed">{managed}</p>
  {/if}
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert">{error}</p>
  {/if}
</div>
