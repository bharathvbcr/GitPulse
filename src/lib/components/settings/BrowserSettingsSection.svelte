<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * What Browser sessions may open (`browser.local_only` in `tools.json`): any
   * website by default, or only this machine's own addresses.
   */
  import { browserIpc } from "../../browser/browserSession";
  import { loadOnce } from "../../settings/loadOnce";
  import { explainError } from "../../workbench/client";
  import Toggle from "../Toggle.svelte";

  /** What is in force; null until it has been read. */
  let localOnly = $state<boolean | null>(null);
  let busy = $state(false);
  let error = $state("");

  async function run(request: () => ReturnType<typeof browserIpc.settings>) {
    busy = true;
    error = "";
    try {
      localOnly = (await request()).local_only;
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  const loader = loadOnce(() => run(browserIpc.settings));
  $effect(() => loader.request());
</script>

<section class="gp-card p-4 flex flex-col gap-2" data-testid="browser-settings">
  <h3 class="gp-label">Browser</h3>
  <Toggle
    label="Only open local addresses"
    description="Browser sessions open any website by default. Turn this on to allow only localhost, 127.x and [::1]. It applies to the next page loaded. Agents can only open local addresses either way."
    checked={localOnly ?? false}
    disabled={busy || localOnly === null}
    onchange={(next) => void run(() => browserIpc.saveSettings({ local_only: next }))}
  />
  {#if error}
    <p class="text-warn text-micro" role="alert" data-testid="browser-settings-error">{error}</p>
    {#if localOnly === null}
      <button type="button" class="gp-btn self-start" data-size="sm" disabled={busy} onclick={() => loader.retry()}>Try again</button>
    {/if}
  {/if}
</section>
