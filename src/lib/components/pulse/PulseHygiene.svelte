<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { computeHygiene } from "../../pulse/metrics";
  import type { PulseCommitSummary } from "../../pulse/types";
  import CheckCircle2 from "@lucide/svelte/icons/check-circle-2";
  import GitMerge from "@lucide/svelte/icons/git-merge";
  import KeyRound from "@lucide/svelte/icons/key-round";
  import Scale from "@lucide/svelte/icons/scale";
  import Users from "@lucide/svelte/icons/users";

  let {
    commits = [],
  }: {
    commits: readonly PulseCommitSummary[];
  } = $props();

  const hygiene = $derived(computeHygiene(commits));
</script>

<div class="grid grid-cols-2 @3xl:grid-cols-5 gap-3">
  <!-- Conventional Commits -->
  <div class="gp-card p-3.5 flex flex-col justify-between">
    <div class="flex items-center justify-between mb-1">
      <span class="gp-label">Conventional</span>
      <CheckCircle2 size={14} class="text-accent shrink-0" />
    </div>
    <div class="flex items-baseline gap-1.5 mt-1">
      <span class="text-display font-semibold tracking-tight text-textPrimary">{hygiene.conventionalPercentage}%</span>
    </div>
    <div class="text-micro text-textMuted mt-1 truncate">
      {hygiene.conventionalCount} of {hygiene.totalCommits} standard
    </div>
  </div>

  <!-- Median Commit Size -->
  <div class="gp-card p-3.5 flex flex-col justify-between">
    <div class="flex items-center justify-between mb-1">
      <span class="gp-label">Median churn</span>
      <Scale size={14} class="text-accent shrink-0" />
    </div>
    <div class="flex items-baseline gap-1.5 mt-1">
      <span class="text-display font-semibold tracking-tight text-textPrimary">{hygiene.medianChurn}</span>
      <span class="text-xs text-textMuted font-normal">lines</span>
    </div>
    <div class="text-micro text-textMuted mt-1 truncate">
      Typical patch size
    </div>
  </div>

  <!-- Signed Commits -->
  <div class="gp-card p-3.5 flex flex-col justify-between">
    <div class="flex items-center justify-between mb-1">
      <span class="gp-label">Signed (not verified)</span>
      <KeyRound size={14} class="text-accent shrink-0" />
    </div>
    <div class="flex items-baseline gap-1.5 mt-1">
      <span class="text-display font-semibold tracking-tight text-textPrimary">{hygiene.signedPercentage === null ? "—" : `${hygiene.signedPercentage}%`}</span>
    </div>
    <div class="text-micro text-textMuted mt-1 truncate">
      {hygiene.signedCount} signed, not verified{hygiene.signatureUnknownCount > 0 ? ` · ${hygiene.signatureUnknownCount} unread` : ""}
    </div>
  </div>

  <!-- Merge Commit % -->
  <div class="gp-card p-3.5 flex flex-col justify-between">
    <div class="flex items-center justify-between mb-1">
      <span class="gp-label">Merge commits</span>
      <GitMerge size={14} class="text-accent shrink-0" />
    </div>
    <div class="flex items-baseline gap-1.5 mt-1">
      <span class="text-display font-semibold tracking-tight text-textPrimary">{hygiene.mergePercentage}%</span>
    </div>
    <div class="text-micro text-textMuted mt-1 truncate">
      {hygiene.mergeCount} branch merges
    </div>
  </div>

  <!-- Co-authored Rate -->
  <div class="gp-card p-3.5 flex flex-col justify-between col-span-2 @xl:col-span-1">
    <div class="flex items-center justify-between mb-1">
      <span class="gp-label">Co-authored</span>
      <Users size={14} class="text-accent shrink-0" />
    </div>
    <div class="flex items-baseline gap-1.5 mt-1">
      <span class="text-display font-semibold tracking-tight text-textPrimary">{hygiene.coAuthorPercentage}%</span>
    </div>
    <div class="text-micro text-textMuted mt-1 truncate">
      Pair programming trailers
    </div>
  </div>
</div>
