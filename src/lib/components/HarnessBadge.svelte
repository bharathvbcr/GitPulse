<script module lang="ts">
  /**
   * The startup probe runs once per app session, not once per mount: the badge
   * moves between the status bar and the title bar as the surface changes, and
   * each move is a fresh mount that must not repeat the loopback sweep.
   */
  let startupProbed = false;
</script>

<script lang="ts">
  import { onMount, tick } from "svelte";
  import { popover, restoreFocusTo, popoverExit } from "../ui/popover";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { repoStore } from "../stores/repoStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import {
    deriveGovernanceSummary,
    harnessStore,
    verdictDetail,
    verdictLabel,
  } from "../stores/harnessStore";
  import {
    harnessPermissionMode,
    harnessPermissionSummary,
    harnessPosturePresentation,
  } from "../harness/availability";
  import { MANVI_FOCUS_TARGETS, manviFocusHint, type ManviFocusId } from "../ui/manviFocus";
  import { accessibleName } from "../ui/accessibleName";
  import { openManviFocus } from "../ui/openManviFocus";
  import { ShieldCheck, ShieldAlert, ShieldQuestionMark, Sparkles, RefreshCw, CircleAlert, Cloud } from "@lucide/svelte";
  import {
    claudeCredentialProblem,
    claudeModelLabel,
    type ClaudeCredentialStatus,
  } from "../workbench/claudeKey";

  /**
   * Whether the Manvi menu is open, bindable so a host (or a test) can open it,
   * and which presentation shows. "full" is the status-bar pill: the "Manvi"
   * label, the model face on wide windows, and a menu that opens upward.
   * "compact" is the title-bar chip for surfaces with no status bar: the shield
   * and the alert only, the same accessible name and tooltip, a menu that opens
   * downward.
   */
  let { open = $bindable(false), variant = "full" }: {
    open?: boolean;
    variant?: "full" | "compact";
  } = $props();

  const instanceId = $props.id();
  let chipEl = $state<HTMLButtonElement | null>(null);
  let menuEl = $state<HTMLElement | null>(null);

  onMount(() => {
    // One probe at startup: the sweep is a handful of loopback connections and
    // a handshake, and the answer decides what the commit box can offer.
    if (startupProbed) return;
    startupProbed = true;
    void harnessStore.refresh();
  });

  /**
   * The menu's navigation items open the card that owns their subject: the
   * connection is configuration (Settings → Agents), a verdict is history of
   * this repository (Work → Overview → Policy activity). Model selection is
   * global and stays in the menu.
   */
  function openManvi(target: ManviFocusId) {
    open = false;
    openManviFocus(target);
  }

  const openPolicyActivity = () => openManvi("activity");

  /**
   * What Manvi itself is set to run on (`manvi use`, read by the backend into
   * `ai.manvi`): the pill shows "Cloud · model" or "Local · model" from it. The
   * same choice carries GitPulse's own AI features (see `aiReadiness`), so the
   * local model picker only shows when Manvi is not on cloud. The Claude
   * credential answer lives in `harnessStore` (asked when the status says
   * cloud) and again here when the menu opens, so a fix made in Settings or
   * with `anthropic-account` shows up.
   */
  let manvi = $derived($harnessStore.ai?.manvi ?? null);
  let cloudChoice = $derived(
    manvi?.state === "ready" && manvi.mode === "cloud" ? { model: manvi.model } : null,
  );
  let manviLocal = $derived(manvi?.state === "ready" && manvi.mode === "local");
  let onCloud = $derived(Boolean(cloudChoice));
  let cloudCredential = $derived<ClaudeCredentialStatus | null>($harnessStore.claudeCredential.status);
  let cloudReadError = $derived($harnessStore.claudeCredential.error);
  function loadCloudCredential() {
    void harnessStore.refreshClaudeCredential();
  }
  /** Unknown until answered: no alert is raised on a credential not yet read. */
  let cloudProblem = $derived(
    !onCloud ? null
      : cloudReadError ? `Couldn't check the Claude credential. ${cloudReadError}`
        : cloudCredential ? claudeCredentialProblem(cloudCredential) : null,
  );
  let cloudAccount = $derived(cloudCredential?.account ?? null);
  let cloudModel = $derived(cloudChoice ? claudeModelLabel(cloudChoice.model) : "");
  let cloudStatus = $derived(
    !cloudChoice ? ""
      : cloudReadError ? `Manvi is set to cloud (${cloudChoice.model}). ${cloudProblem}`
      : cloudProblem ? `Manvi is set to cloud (${cloudChoice.model}) but cannot run: ${cloudProblem}`
        : cloudAccount
          ? `Manvi uses cloud: ${cloudChoice.model}, billed to Anthropic account ${cloudAccount.name}${
            cloudAccount.workspace ? ` (workspace ${cloudAccount.workspace})` : ""}.`
          : cloudCredential?.keySaved
            ? `Manvi uses cloud: ${cloudChoice.model}, billed to the key saved in Waylode.`
            : `Manvi uses cloud: ${cloudChoice.model}. Checking its credential…`,
  );

  /** Focus moves into the menu on open so the keyboard lands on the model list. */
  function toggleMenu() {
    open = !open;
    if (open && onCloud) void loadCloudCredential();
    if (open) void tick().then(() => menuEl?.querySelector<HTMLElement>("select")?.focus());
  }

  /**
   * Right-aligned to the chip, since it sits at the window's right: under it
   * from the title bar, above it from the status bar, where below is off the
   * bottom of the window (the popover flips if the preferred side cannot hold
   * the menu). Escape returns focus to the chip; the chip counts as
   * inside, or its own pointerdown would close the menu before its click.
   */
  const menuPopover = $derived({
    anchor: { kind: "element" as const, element: chipEl,
      gap: 6,
      place: variant === "full" ? ("above" as const) : ("below" as const),
      align: "end" as const,
    },
    dismiss: {
      inside: "[data-manvi-menu], [data-manvi-chip]",
      escape: "capture" as const,
      resize: true,
    },
    onDismiss: (reason: string) => {
      open = false;
      if (reason === "escape") restoreFocusTo(chipEl);
    },
  });

  // Settings opens with or without a repository; Overview is a repository
  // view, so an item that lands there stays disabled until a repo is open.
  let hasRepo = $derived(Boolean($repoStore.currentPath));
  function reachableFor(target: ManviFocusId): boolean {
    return MANVI_FOCUS_TARGETS[target].destination.kind === "settings" || hasRepo;
  }
  let unreachableHint = "Open a repository to see its policy activity.";

  let harness = $derived($harnessStore.harness);
  let ai = $derived($harnessStore.ai);
  let preferred = $derived($harnessStore.preferred);
  let endpoints = $derived(ai?.endpoints.filter((endpoint) => endpoint.reachable) ?? []);
  let preferredKey = $derived(preferred ? JSON.stringify([preferred.base_url, preferred.model]) : "");
  let preferredListed = $derived(!preferred || endpoints.some((endpoint) =>
    endpoint.base_url === preferred.base_url && endpoint.models.includes(preferred.model),
  ));
  let modelReady = $derived(Boolean(
    !$harnessStore.isProbing && !$harnessStore.error && ai?.ready && ai.selected &&
    (!preferred || (preferred.base_url === ai.selected.base_url && preferred.model === ai.selected.model)),
  ));
  /** Local discovery's own trouble, shown on the local model row. */
  let localAttention = $derived(!$harnessStore.isProbing && Boolean($harnessStore.error || (ai && !modelReady)));
  /** The pill's alert: what Manvi runs on is unusable. On cloud that is the credential, not local discovery. */
  let modelAttention = $derived(onCloud ? Boolean(cloudProblem) : localAttention);
  let modelStatus = $derived(
    $harnessStore.isProbing
      ? preferred ? `Checking ${preferred.model}…` : "Refreshing local models…"
      : $harnessStore.error
        ? `Couldn't check local models. ${$harnessStore.error} Refresh to try again.`
        : modelReady && ai?.selected
          ? `${preferred ? "Using" : "Automatically using"} ${ai.selected.model}.`
          : preferred
            ? `${preferred.model} is unavailable. Choose another model or refresh.`
            : ai
              ? "No local models available. Start a local model server, then refresh."
              : "Local models have not been checked. Refresh to discover models.",
  );
  let refreshLabel = $derived($harnessStore.isProbing
    ? "Refreshing local models"
    : $harnessStore.error ? "Try local model discovery again" : "Refresh local models");
  /**
   * Closed chip label. A failed model check reads "Failed"; the icon
   * button beside it is the retry. The failure sentence stays on the tooltip.
   */
  let localFace = $derived(
    $harnessStore.isProbing
      ? "Checking…"
      : $harnessStore.error
        ? "Failed"
        : preferred
          ? preferred.model
          : modelReady && ai?.selected
            ? `Automatic · ${ai.selected.model}`
            : ai
              ? "No models"
              : "Not checked",
  );
  /** The pill's face: Manvi's own mode, "Cloud · <model>" or "Local · <model>", else local discovery's. */
  let closedFace = $derived(
    onCloud ? `Cloud · ${cloudModel}` : manviLocal ? `Local · ${manvi?.model || localFace}` : localFace,
  );
  /** The Automatic choice. When it is selected, its label is the local face. */
  let automaticOption = $derived(preferred ? "Automatic" : localFace);
  let discoveryNote = $derived(
    endpoints.some((endpoint) => endpoint.models.length > 0)
      ? ""
      : $harnessStore.isProbing
        ? "Looking for local models…"
        : "No local models available",
  );
  let verdict = $derived($harnessStore.lastVerdict);
  let permissionMode = $derived(harnessPermissionMode(harness));
  let posture = $derived(harnessPosturePresentation(harness?.posture));
  let governance = $derived(deriveGovernanceSummary($harnessStore));
  /**
   * Not probed yet is unknown, never a neutral that reads as "fine".
   * A non-strict posture, degraded/demoted verdict, active override grant, or
   * refused grant ledger elevates a connected chip to warn (or danger for yolo)
   * so relaxed or overridden runs never render as strictly clean.
   */
  let harnessTone = $derived(
    permissionMode === "blocked" ? "danger"
      : permissionMode === "unguarded" ? "warn"
        : permissionMode === "connected"
          ? governance.tone === "danger" ? "danger"
            : governance.hasWarning ? "warn"
              : "ok"
          : governance.hasWarning ? (governance.tone === "danger" ? "danger" : "warn")
            : "unknown",
  );
  let modelTone = $derived(
    $harnessStore.error && !$harnessStore.isProbing ? "text-danger" : modelReady ? "text-accent" : "text-textMuted",
  );
  /** What screen readers and the tooltip hear about the model Manvi uses. */
  let manviModelStatus = $derived(onCloud ? cloudStatus : modelStatus);

  /** The chip's accessible name keeps "Manvi" and the state when only the shield shows. */
  let harnessStateWord = $derived(
    permissionMode === "connected" ? "policy checks connected"
      : permissionMode === "blocked" ? "policy checks failing"
        : permissionMode === "unguarded" ? "not installed"
          : "not checked",
  );
  let chipLabel = $derived(
    accessibleName(
      ["Manvi", closedFace],
      governance.hasWarning ? `${harnessStateWord} — ${governance.summary}` : harnessStateWord,
    ),
  );
  /** A fired rule or an unchecked action never hides behind the menu. */
  let verdictInline = $derived(verdict?.status === "blocked" || verdict?.status === "unchecked");
  let showGovernanceMenuSection = $derived(
    Boolean(posture) ||
      governance.hasWarning ||
      governance.activeGrantCount > 0 ||
      Boolean(governance.refusedLedgerError) ||
      Boolean(governance.grantsLoadError),
  );
  let showGovernanceActivityLink = $derived(
    governance.hasWarning ||
      governance.activeGrantCount > 0 ||
      Boolean(governance.refusedLedgerError) ||
      Boolean(governance.grantsLoadError),
  );

  let chipTitle = $derived(
    `${harnessPermissionSummary(harness)}${
      posture ? `\nPosture: ${posture.badge} — ${posture.description}` : ""
    }${
      governance.hasWarning ? `\nNon-strict: ${governance.summary}` : ""
    }${harness?.binary ? `\n${harness.binary}` : ""}\n${manviModelStatus}`,
  );
  let openManviTitle = $derived(reachableFor("harness") ? manviFocusHint("harness") : unreachableHint);
  let governanceActivityTitle = $derived(
    `${governance.summary ? `${governance.summary}\n` : ""}${
      reachableFor("activity") ? manviFocusHint("activity") : unreachableHint
    }`,
  );

  let modelTitle = $derived(
    `${modelStatus}${
      discoveryNote && !modelStatus.includes(discoveryNote) ? `\n${discoveryNote}` : ""
    }${preferred ? `\n${preferred.model} at ${preferred.base_url}`
      : modelReady && ai?.selected ? `\n${ai.selected.base_url}` : ""}${
      modelReady ? `\n${ai?.model_info?.describe ?? "context window not probed"}` : ""
    }\nChoose a local model.`,
  );

  let verdictTitle = $derived(
    verdict
      ? `${verdictDetail(verdict)}\n${reachableFor("activity") ? manviFocusHint("activity") : unreachableHint}`
      : unreachableHint,
  );

  function pickModel(key: string) {
    if (key === "") {
      void harnessStore.selectModel(null);
      return;
    }
    for (const endpoint of endpoints) {
      const model = endpoint.models.find((model) => JSON.stringify([endpoint.base_url, model]) === key);
      if (model !== undefined) {
        void harnessStore.selectModel({ base_url: endpoint.base_url, model });
        return;
      }
    }
  }
</script>

{#snippet verdictButton(inline: boolean)}
  {#if verdict}
    <button
      type="button"
      onclick={openPolicyActivity}
      disabled={!reachableFor("activity")}
      title={verdictTitle}
      role={inline ? undefined : "menuitem"}
      data-waylode-protected={inline ? "true" : undefined}
      class={inline
        ? "gp-chip shrink-0 gap-1.5 enabled:cursor-pointer disabled:cursor-default"
        : "gp-menu-item disabled:cursor-default disabled:opacity-50 disabled:hover:bg-transparent"}
      data-tone={inline ? (verdict.status === "blocked" ? "danger" : "unknown") : undefined}
    >
      <ShieldQuestionMark size={12} />
      <span class="truncate max-w-[150px]">{verdictLabel(verdict)}</span>
    </button>
  {/if}
{/snippet}

{#if $interfaceStore.showHarnessBadges}
<div class="flex items-center gap-1.5" data-testid="manvi-status" data-variant={variant}>
  <!-- One chip for Manvi: its tone combines permission mode and governance
       strictness, so connected-strict, relaxed/overridden/degraded, unavailable,
       and not-probed stay distinct states. Posture (rank 0) and active grant
       count / refused-ledger alerts (rank 1) stay pinned in both full and
       compact variants while secondary model labels drop first at narrow
       widths, matching Manvi TUI statusbar priority. -->
  <button
    bind:this={chipEl}
    type="button"
    onclick={toggleMenu}
    title={chipTitle}
    aria-label={chipLabel}
    aria-haspopup="menu"
    aria-expanded={open}
    data-manvi-chip
    data-waylode-protected="true"
    class="gp-chip {variant === "full" ? "min-h-5" : "min-h-6"} shrink-0 cursor-pointer gap-1.5"
    data-tone={harnessTone}
  >
    {#if permissionMode === "connected" && !governance.hasWarning}
      <ShieldCheck size={12} />
    {:else if permissionMode === "not-probed" && !governance.hasWarning}
      <ShieldQuestionMark size={12} />
    {:else}
      <ShieldAlert size={12} />
    {/if}
    <span class={variant === "full" ? "font-medium max-[1099px]:sr-only" : "sr-only"}>Manvi</span>
    {#if posture}
      <span
        class="font-mono text-micro leading-none shrink-0 {posture.relaxed ? "font-semibold" : "opacity-85"}"
        data-manvi-posture={posture.raw}
      >{posture.badge}</span>
    {/if}
    {#if governance.activeGrantCount > 0}
      <span
        class="font-mono text-micro leading-none font-semibold shrink-0"
        data-manvi-grants={governance.activeGrantCount}
      >{governance.activeGrantCount} {governance.activeGrantCount === 1 ? "grant" : "grants"}</span>
    {/if}
    {#if governance.refusedLedgerError}
      <span
        class="font-mono text-micro leading-none font-semibold shrink-0"
        data-manvi-refused-ledger
      >Refused</span>
    {/if}
    {#if modelAttention}
      <CircleAlert size={12} class="shrink-0 text-danger" aria-hidden="true" />
    {/if}
    {#if variant === "full"}
      {#if onCloud}
        <span class="inline-flex min-w-0 items-center gap-1" data-manvi-cloud>
          <Cloud size={12} class="shrink-0" aria-hidden="true" />
          <span class="max-[1099px]:sr-only">Cloud</span>
          <span class="hidden max-w-32 truncate min-[1440px]:inline">· {cloudModel}</span>
        </span>
      {:else}
        <span class="hidden min-w-0 max-w-40 truncate min-[1440px]:inline">{closedFace}</span>
      {/if}
    {:else if onCloud}
      <Cloud size={12} class="shrink-0" aria-hidden="true" />
    {/if}
  </button>

  <!-- Screen readers get the model state whether or not the menu is open. -->
  <span id="{instanceId}-model-status" class="sr-only" role="status" aria-live="polite" aria-atomic="true">{manviModelStatus}</span>

  {#if verdict && verdictInline}
    {@render verdictButton(true)}
  {/if}

  {#if open}
    <div
      bind:this={menuEl}
      use:portal={"body"}
      use:popover={menuPopover} out:popoverExit
      data-manvi-menu
      class="fixed gp-menu gp-pop w-72 shadow-float text-xs"
      style="z-index: {LAYERS.MENU}"
      role="menu"
      aria-label="Manvi and local model"
    >
      <div role="none" class="flex flex-col gap-1.5 p-1.5">
        {#if cloudChoice}
          <p class="gp-label px-1">Manvi's model</p>
          <div role="none" class="flex items-start gap-2 px-1" data-manvi-cloud-row title={cloudStatus}>
            <Cloud size={12} class="mt-0.5 shrink-0 {cloudProblem ? "text-danger" : "text-accent"}" aria-hidden="true" />
            <div role="none" class="min-w-0">
              <div class="truncate">Cloud · {cloudChoice.model}</div>
              <div class="truncate text-textMuted">
                {#if cloudProblem}
                  <span class="text-danger">{cloudProblem}</span>
                {:else if cloudAccount}
                  Account {cloudAccount.name}{cloudAccount.workspace ? ` · ${cloudAccount.workspace}` : ""}
                {:else if cloudCredential?.keySaved}
                  Key saved in Waylode
                {:else}
                  Checking the credential…
                {/if}
              </div>
            </div>
          </div>
          <button
            type="button"
            role="menuitem"
            onclick={() => openManvi("model")}
            disabled={!reachableFor("model")}
            title={manviFocusHint("model")}
            class="gp-menu-item disabled:cursor-default disabled:opacity-50 disabled:hover:bg-transparent"
          >
            <Sparkles size={12} class="text-textMuted" />
            <span>Change Manvi's model</span>
          </button>
          <span class="gp-menu-sep" role="separator"></span>
        {/if}
        {#if !cloudChoice}
        <p class="gp-label px-1">Local model</p>
        <div role="none" class="flex items-center gap-1.5">
          <!-- Native selection supplies keyboard navigation, typeahead and
               dismissal. The select stays for the model list, but it is drawn
               invisibly over a short face: its closed width follows the face,
               not the longest option, and a long model name ellipsizes. The
               failure sentence is the tooltip. -->
          <div class="relative min-w-0 flex-1 focus-within:outline-2 focus-within:-outline-offset-2 focus-within:outline-accent">
            <span class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 {modelTone}" aria-hidden="true">
              {#if localAttention}
                <CircleAlert size={12} />
              {:else}
                <Sparkles size={12} />
              {/if}
            </span>
            <span aria-hidden="true" data-manvi-face={localFace} class="gp-select block truncate pl-7 pr-5">{localFace}</span>
            <select
              aria-label="Local model"
              aria-describedby="{instanceId}-model-status"
              aria-busy={$harnessStore.isProbing}
              title={modelTitle}
              value={preferredKey}
              onchange={(event) => pickModel(event.currentTarget.value)}
              class="absolute inset-0 h-full w-full cursor-pointer opacity-0"
            >
              <option value="">{automaticOption}</option>
              {#if preferred && !preferredListed}
                <option value={preferredKey} disabled>{preferred.model} ({$harnessStore.isProbing ? "checking…" : "unavailable"})</option>
              {/if}
              {#each endpoints as endpoint (endpoint.base_url)}
                <optgroup label={endpoint.base_url}>
                  {#each endpoint.models as model (model)}
                    <option value={JSON.stringify([endpoint.base_url, model])}>{model}</option>
                  {/each}
                </optgroup>
              {/each}
            </select>
          </div>
          <button
            type="button"
            class="gp-icon-btn shrink-0"
            data-size="sm"
            aria-label={refreshLabel}
            title={refreshLabel}
            disabled={$harnessStore.isProbing}
            onclick={() => { if (!$harnessStore.isProbing) void harnessStore.refreshAi(); }}
          >
            <RefreshCw size={11} class={$harnessStore.isProbing ? "animate-spin motion-reduce:animate-none" : ""} aria-hidden="true" />
          </button>
        </div>
        <span class="gp-menu-sep" role="separator"></span>
        {/if}
        {#if showGovernanceMenuSection}
          <div role="none" class="flex flex-col gap-1 px-1" data-manvi-governance>
            <div role="none" class="flex items-center justify-between gap-2">
              <p class="gp-label">Policy governance</p>
              {#if posture}
                <span class="gp-chip font-mono" data-kind="label" data-tone={posture.tone}>{posture.badge}</span>
              {/if}
            </div>
            {#if posture}
              <p class="text-micro text-textMuted leading-snug">{posture.description}</p>
            {/if}
            {#if governance.hasWarning}
              <div class="gp-notice mx-0 py-1.5 px-2 text-micro" data-tone={governance.tone === "danger" ? "danger" : "warn"} role="status">
                <div role="none" class="min-w-0 flex-1 space-y-0.5">
                  <div class="font-medium">Non-strict run</div>
                  <div class="text-textMuted leading-snug">{governance.summary}</div>
                </div>
              </div>
            {/if}
            {#if showGovernanceActivityLink}
              <button
                type="button"
                role="menuitem"
                onclick={openPolicyActivity}
                disabled={!reachableFor("activity")}
                title={governanceActivityTitle}
                data-testid="manvi-open-policy-activity"
                class="gp-menu-item disabled:cursor-default disabled:opacity-50 disabled:hover:bg-transparent"
              >
                <ShieldAlert size={12} class="text-textMuted" />
                <span>Review grants &amp; policy activity</span>
              </button>
            {/if}
          </div>
          <span class="gp-menu-sep" role="separator"></span>
        {/if}
        {#if verdict && !verdictInline}
          {@render verdictButton(false)}
        {/if}
        <button
          type="button"
          role="menuitem"
          onclick={() => openManvi("harness")}
          disabled={!reachableFor("harness")}
          title={openManviTitle}
          class="gp-menu-item disabled:cursor-default disabled:opacity-50 disabled:hover:bg-transparent"
        >
          <ShieldCheck size={12} class="text-textMuted" />
          <span>Open Manvi policy</span>
        </button>
      </div>
    </div>
  {/if}
</div>
{/if}
