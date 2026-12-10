<script lang="ts">
  import { ArrowDown, ArrowUp } from "@lucide/svelte";
  import { interfaceStore, type StatusBarWidgetId } from "../../stores/interfaceStore";
  import { hostPlatform } from "../../stores/platformStore";
  import { REGISTERED_VIEWS } from "../../views/viewRegistry";
  import { VIEW_NAV } from "../../views/viewNav";
  import type { GlobalSurfaceName } from "../../features/catalog";
  import type { StatusBarMode } from "../../ui/statusBarMode";
  import type { DiagnosticsButtonMode } from "../../ui/diagnosticsButton";
  import type { HeaderLabelMode } from "../../ui/headerLabels";
  import type { CodePercentageMode } from "../../language/barStats";
  import type { SettingsSubTabId } from "../../ui/settingsSections";
  import {
    describeLaunchAtLogin,
    readLaunchAtLogin,
    writeLaunchAtLogin,
    type LaunchAtLogin,
  } from "../../desktop/launchAtLogin";
  import {
    launchAtLoginMechanism,
    shortcutTextLabel,
    statusIconLocationName,
    statusIconSettingLabel,
  } from "../../ui/platformCopy";
  import Checkbox from "../Checkbox.svelte";
  import LazyMount from "../LazyMount.svelte";
  import SettingToggle from "../SettingToggle.svelte";
  import SettingSegment from "../SettingSegment.svelte";
  import FeatureSettings from "../FeatureSettings.svelte";
  import KeybindingsSettings from "../KeybindingsSettings.svelte";
  import SettingsDisclosure from "./SettingsDisclosure.svelte";

  const loadModsSection = () => import("./ModsSettingsSection.svelte");
  const loadProfilesSection = () => import("./ProfilesSettingsSection.svelte");

  let {
    active = false,
    activeSubTab = "layout",
    shown,
    expandedDisclosures = new Set<string>(),
  }: {
    active?: boolean;
    activeSubTab?: SettingsSubTabId;
    shown: (id: string) => boolean;
    expandedDisclosures?: ReadonlySet<string>;
  } = $props();

  const any = (ids: readonly string[]): boolean => ids.some(shown);

  // Only the very first open shows "Checking…"; later opens keep the last known
  // state while the read-back runs, so the toggle does not blink disabled.
  let launchAtLogin = $state<LaunchAtLogin>({ state: "loading" });
  const launchRow = $derived(describeLaunchAtLogin(launchAtLogin));

  async function refreshLaunchAtLogin() {
    launchAtLogin = await readLaunchAtLogin();
  }

  async function setLaunchAtLogin(next: boolean) {
    launchAtLogin = await writeLaunchAtLogin(next);
  }

  $effect(() => {
    if (active) void refreshLaunchAtLogin();
  });

  let hiddenViews = $derived($interfaceStore.hiddenViews);

  const SIDEBAR_SIDE_OPTIONS = [
    { value: "left" as const, label: "Left", title: "Dock sidebar on the left edge" },
    { value: "right" as const, label: "Right", title: "Dock sidebar on the right edge" },
  ];

  const STATUS_WIDGET_LABELS: readonly { id: StatusBarWidgetId; label: string }[] = [
    { id: "language", label: "Language bar" },
    { id: "cadence", label: "Commit cadence" },
    { id: "host_load", label: "Host load meter" },
    { id: "manvi", label: "Manvi badge" },
    { id: "palette", label: "Palette button" },
    { id: "shortcuts", label: "Shortcuts button" },
  ];

  const SURFACE_VISIBILITY_OPTIONS: readonly { id: GlobalSurfaceName; label: string }[] = [
    { id: "fleet", label: "Fleet" },
    { id: "agents", label: "Agents" },
    { id: "tasks", label: "Tasks" },
  ];

  function moveViewOrder(index: number, delta: -1 | 1) {
    const order = [...$interfaceStore.viewOrder];
    const target = index + delta;
    if (target < 0 || target >= order.length) return;
    const [moved] = order.splice(index, 1);
    order.splice(target, 0, moved);
    interfaceStore.setViewOrder(order);
  }

  const STATUS_BAR_OPTIONS: readonly { value: StatusBarMode; label: string; title: string }[] = [
    { value: "full", label: "Full", title: "Branch, changes, commit cadence and shortcut hints" },
    { value: "minimal", label: "Compact", title: "Branch and anything needing attention only" },
    { value: "hidden", label: "Hidden", title: "No status bar unless something needs attention" },
  ];

  const HEADER_LABEL_OPTIONS: readonly {
    value: HeaderLabelMode;
    label: string;
    title: string;
  }[] = [
    { value: "auto", label: "Automatic", title: "Show words on header buttons when the window is wide enough" },
    { value: "icons", label: "Icons only", title: "Keep header buttons to their icons at every width" },
  ];

  const DIAGNOSTICS_OPTIONS: readonly {
    value: DiagnosticsButtonMode;
    label: string;
    title: string;
  }[] = [
    { value: "always", label: "Always", title: "Keep the diagnostics button in the header" },
    {
      value: "issues",
      label: "When recorded",
      title: "Show it only once an error or warning has been recorded",
    },
  ];

  const CODE_PERCENTAGE_OPTIONS: readonly {
    value: CodePercentageMode;
    label: string;
    title: string;
  }[] = [
    {
      value: "code-only",
      label: "Only code files",
      title: "Exclude Markdown, notes, and documentation from code percentage",
    },
    {
      value: "all",
      label: "Include notes",
      title: "Include markdowns and notes with an explanatory note",
    },
  ];
</script>

<div class="flex flex-col gap-4">
  <div data-settings-subpanel="layout" hidden={activeSubTab !== "layout"} class="flex flex-col gap-4">
    <section
      class="gp-card p-4 flex flex-col gap-1"
      hidden={!any(["status-icon", "hide-dock", "status-icon-counts", "launch-at-login"])}
    >
      <h3 class="gp-label mb-1">Background and startup</h3>
      <div data-setting="status-icon" hidden={!shown("status-icon")}>
        <SettingToggle
          label={statusIconSettingLabel($hostPlatform.os)}
          description="Show repository status while Waylode is in the background. Closing the window hides it; use Quit to exit."
          ariaLabel={`Show ${statusIconLocationName($hostPlatform.os)} status icon`}
          checked={$interfaceStore.showStatusIcon}
          onchange={(next) => interfaceStore.setShowStatusIcon(next)}
        />
      </div>
      <!-- Both rows act only while the status icon is on, so they sit
           under it, indented. -->
      <div class="flex flex-col gap-1 pl-4">
        <div data-setting="hide-dock" hidden={!shown("hide-dock")}>
          <SettingToggle
            label="Hide Dock icon while closed"
            description="Keep Waylode in the menu bar only after you close the window. Opening Waylode from the status panel restores the Dock."
            ariaLabel="Hide Dock icon while the main window is closed"
            checked={$interfaceStore.hideDockWhenClosed}
            disabled={!$interfaceStore.showStatusIcon}
            onchange={(next) => interfaceStore.setHideDockWhenClosed(next)}
          />
        </div>
        <div data-setting="status-icon-counts" hidden={!shown("status-icon-counts")}>
          <SettingToggle
            label="Show counts beside the icon"
            description={`Optional changed and conflict counts next to the ${statusIconLocationName($hostPlatform.os)} glyph. Off by default.`}
            ariaLabel={`Show counts beside the ${statusIconLocationName($hostPlatform.os)} status icon`}
            checked={$interfaceStore.statusIconCounts}
            disabled={!$interfaceStore.showStatusIcon}
            onchange={(next) => interfaceStore.setStatusIconCounts(next)}
          />
        </div>
      </div>
      <div data-setting="launch-at-login" hidden={!shown("launch-at-login")}>
        <SettingToggle
          label="Open at login"
          description={`Start Waylode when you sign in. Uses ${launchAtLoginMechanism($hostPlatform.os)}; the operating system is the source of truth.`}
          ariaLabel="Open Waylode at login"
          checked={launchAtLogin.state === "on"}
          disabled={launchRow.disabled}
          onchange={(next) => void setLaunchAtLogin(next)}
        />
        {#if launchRow.note}
          <p
            class="mt-1 text-micro {launchRow.note.tone === 'warn' ? 'text-warn' : 'text-textMuted'}"
            role="status"
          >
            {launchRow.note.text}
          </p>
        {/if}
      </div>
    </section>

    <section
      class="gp-card p-4 flex flex-col gap-4"
      hidden={!any(["header-labels", "diagnostics-button"])}
    >
      <h3 class="gp-label">Header</h3>
      <div data-setting="header-labels" hidden={!shown("header-labels")}>
        <div class="text-textPrimary text-meta font-medium mb-2">Button labels</div>
        <SettingSegment
          ariaLabel="Header button labels"
          options={HEADER_LABEL_OPTIONS}
          value={$interfaceStore.headerLabels}
          onselect={(mode) => interfaceStore.setHeaderLabels(mode)}
        />
        <p class="text-textMuted text-micro mt-1.5">
          Automatic shows words on the header's buttons from 1100 px of window width
          and icons below it.
        </p>
      </div>

      <div data-setting="diagnostics-button" hidden={!shown("diagnostics-button")}>
        <div class="text-textPrimary text-meta font-medium mb-2">Diagnostics button</div>
        <SettingSegment
          ariaLabel="Diagnostics button visibility"
          options={DIAGNOSTICS_OPTIONS}
          value={$interfaceStore.diagnosticsButton}
          onselect={(mode) => interfaceStore.setDiagnosticsButton(mode)}
        />
      </div>
    </section>

    <section
      class="gp-card p-4 flex flex-col gap-1"
      hidden={!any(["status-bar", "language-bar", "harness-badges"])}
    >
      <h3 class="gp-label mb-1">Status bar</h3>
      <div data-setting="status-bar" hidden={!shown("status-bar")} class="pb-2">
        <div class="text-textPrimary text-meta font-medium mb-2">Detail</div>
        <SettingSegment
          ariaLabel="Status bar detail"
          options={STATUS_BAR_OPTIONS}
          value={$interfaceStore.statusBarMode}
          onselect={(mode) => interfaceStore.setStatusBarMode(mode)}
        />
        <p class="text-textMuted text-micro mt-1.5">
          A hidden bar still comes back for a parked merge or rebase, unresolved
          conflicts, or a stalled file watcher — decluttering never costs you a
          warning.
        </p>
      </div>
      <div data-setting="language-bar" hidden={!shown("language-bar")}>
        <SettingToggle
          label="Language mix"
          description="Dominant language in the status bar; click it for the full breakdown."
          ariaLabel="Show the language mix in the status bar"
          checked={$interfaceStore.showLanguageBar}
          onchange={(next) => interfaceStore.setShowLanguageBar(next)}
        />
        {#if $interfaceStore.showLanguageBar}
          <div class="mt-1 mb-2 pl-4 flex flex-col gap-1.5">
            <div class="text-textPrimary text-meta font-medium">Code percentage basis</div>
            <SettingSegment
              ariaLabel="Code percentage calculation options"
              options={CODE_PERCENTAGE_OPTIONS}
              value={$interfaceStore.codePercentageMode}
              onselect={(mode) => interfaceStore.setCodePercentageMode(mode)}
            />
            <p class="text-textMuted text-micro">
              {$interfaceStore.codePercentageMode === "code-only"
                ? "Percentages reflect only programming code files; markdowns and notes are excluded."
                : "Note: Markdowns and note files are counted toward percentages with an explanatory note."}
            </p>
          </div>
        {/if}
      </div>
      <div data-setting="harness-badges" hidden={!shown("harness-badges")}>
        <SettingToggle
          label="Manvi status"
          description="Policy and local-model status: in the status bar on a repository, in the title bar on Fleet, Agents and Tasks."
          ariaLabel="Show Manvi status"
          checked={$interfaceStore.showHarnessBadges}
          onchange={(next) => interfaceStore.setShowHarnessBadges(next)}
        />
      </div>
    </section>

    <section
      class="gp-card p-4 flex flex-col gap-1"
      hidden={!any(["repo-tabs", "stack-worktree-tabs", "collapse-inactive-group-tabs", "collapse-inactive-include-shells"])}
    >
      <h3 class="gp-label mb-1">Repository tabs</h3>
      <div data-setting="repo-tabs" hidden={!shown("repo-tabs")}>
        <SettingToggle
          label="Hide repository tabs when alone"
          description="Drops the tab strip while only one repository is open."
          ariaLabel="Hide the repository tab strip while a single repository is open"
          checked={$interfaceStore.autoHideRepoTabs}
          onchange={(next) => interfaceStore.setAutoHideRepoTabs(next)}
        />
      </div>
      <div data-setting="stack-worktree-tabs" hidden={!shown("stack-worktree-tabs")}>
        <SettingToggle
          label="Stack worktree tabs"
          description="Worktrees of one repository share a tab with a switcher, instead of a tab each."
          ariaLabel="Stack the worktrees of one repository into a single tab"
          checked={$interfaceStore.stackWorktreeTabs}
          onchange={(next) => interfaceStore.setStackWorktreeTabs(next)}
        />
      </div>
      <div data-setting="collapse-inactive-group-tabs" hidden={!shown("collapse-inactive-group-tabs")}>
        <SettingToggle
          label="Collapse inactive tabs in groups"
          description="In tab groups, collapses inactive tabs into the group header to focus on active tabs."
          ariaLabel="Collapse inactive tabs in tab groups to focus on active tabs"
          checked={$interfaceStore.collapseInactiveGroupTabs}
          onchange={(next) => interfaceStore.setCollapseInactiveGroupTabs(next)}
        />
      </div>
      <div data-setting="collapse-inactive-include-shells" hidden={!shown("collapse-inactive-include-shells")}>
        <SettingToggle
          label="Collapse tabs with active shells"
          description="When collapsing inactive tabs in groups, also collapse tabs running background terminal shells."
          ariaLabel="Collapse inactive tabs with active terminal shells"
          checked={$interfaceStore.collapseInactiveIncludeShells}
          onchange={(next) => interfaceStore.setCollapseInactiveIncludeShells(next)}
        />
      </div>
    </section>

    <section
      class="gp-card p-4 flex flex-col gap-3"
      hidden={!shown("workspace-chrome")}
    >
      <h3 class="gp-label">Workspace frame &amp; status bar widgets</h3>
      <div data-setting="workspace-chrome" hidden={!shown("workspace-chrome")} class="flex flex-col gap-3">
        <div class="flex items-center justify-between gap-4">
          <div>
            <div class="text-xs font-medium text-textPrimary">Sidebar placement</div>
            <p class="text-micro text-textMuted">Dock the primary sidebar on the left or right side.</p>
          </div>
          <SettingSegment
            ariaLabel="Sidebar placement"
            options={SIDEBAR_SIDE_OPTIONS}
            value={$interfaceStore.sidebarSide}
            onselect={(side) => interfaceStore.setSidebarSide(side)}
          />
        </div>
        <SettingToggle
          label="Zen focus mode"
          description={`Hide header, sidebar, and status bar chrome for focused code or diff reading ${shortcutTextLabel("(⌥⇧Z)", $hostPlatform.os)}.`}
          ariaLabel="Toggle Zen focus mode"
          checked={$interfaceStore.zenMode}
          onchange={(next) => interfaceStore.setZenMode(next)}
        />
        <div>
          <div class="text-textPrimary text-meta font-medium mb-1.5">Status bar widgets</div>
          <div class="grid grid-cols-2 sm:grid-cols-3 gap-x-4 gap-y-1">
            {#each STATUS_WIDGET_LABELS as w (w.id)}
              <Checkbox
                label={w.label}
                ariaLabel="Show {w.label} in status bar"
                checked={$interfaceStore.statusBarWidgets[w.id]}
                onchange={(next) => interfaceStore.setStatusBarWidget(w.id, next)}
              />
            {/each}
          </div>
        </div>
      </div>
    </section>
  </div>

  <div data-settings-subpanel="views" hidden={activeSubTab !== "views"} class="flex flex-col gap-4">
    <div class="gp-card p-4 flex flex-col gap-4" data-setting="view-visibility" hidden={!shown("view-visibility")}>
      <p class="text-textMuted text-micro leading-relaxed">
        Unchecking a view removes it from the header only. It stays reachable from
        the command palette ({shortcutTextLabel("⌘K", $hostPlatform.os)}) and the View menu, the view you are currently in
        always shows, and Work reappears on its own while conflicts are
        unresolved — its Overview leads with the conflict editor until they are.
      </p>

      <!-- One flat list: the header is four tabs, so grouping
           them under "header tabs" / "header menu" headings would
           be describing a distinction that no longer exists. -->
      <div class="grid grid-cols-2 gap-x-6 gap-y-1">
        {#each VIEW_NAV as item (item.id)}
          {@const isShown = !hiddenViews.includes(item.id)}
          <Checkbox
            label={item.label}
            ariaLabel="Show {item.label} in the header"
            checked={isShown}
            onchange={(picked) => interfaceStore.setViewHidden(item.id, !picked)}
          />
        {/each}
      </div>

      <div class="flex items-center justify-between gap-3">
        <span class="text-textMuted text-micro">
          {hiddenViews.length === 0
            ? "Every view is listed in the header."
            : `${hiddenViews.length} view${hiddenViews.length === 1 ? "" : "s"} hidden from the header.`}
        </span>
        <button
          type="button"
          onclick={() => interfaceStore.showAllViews()}
          disabled={hiddenViews.length === 0}
          class="gp-btn shrink-0"
          data-size="sm"
        >
          Show all
        </button>
      </div>
    </div>

    <div class="gp-card p-4 flex flex-col gap-4" data-setting="view-sections" hidden={!shown("view-sections")}>
      <div>
        <h3 class="gp-label mb-1">Header view order</h3>
        <div class="flex flex-col gap-1">
          {#each $interfaceStore.viewOrder as tab, idx (tab)}
            {@const label = VIEW_NAV.find((v) => v.id === tab)?.label ?? tab}
            <div class="flex items-center justify-between py-1 px-2 rounded-lg bg-background/40 border border-edge">
              <span class="text-xs text-textPrimary">{label}</span>
              <div class="flex items-center gap-1">
                <button type="button" class="gp-icon-btn" disabled={idx === 0} onclick={() => moveViewOrder(idx, -1)} aria-label="Move {label} earlier">
                  <ArrowUp size={12} />
                </button>
                <button type="button" class="gp-icon-btn" disabled={idx === $interfaceStore.viewOrder.length - 1} onclick={() => moveViewOrder(idx, 1)} aria-label="Move {label} later">
                  <ArrowDown size={12} />
                </button>
              </div>
            </div>
          {/each}
        </div>
      </div>
      <div>
        <h3 class="gp-label mb-1">Global surfaces in header</h3>
        <div class="grid grid-cols-3 gap-2">
          {#each SURFACE_VISIBILITY_OPTIONS as surf (surf.id)}
            <Checkbox
              label={surf.label}
              ariaLabel="Show {surf.label} in header"
              checked={!$interfaceStore.hiddenSurfaces.includes(surf.id)}
              onchange={(picked) => interfaceStore.setSurfaceHidden(surf.id, !picked)}
            />
          {/each}
        </div>
      </div>
      <div>
        <div class="flex items-center justify-between mb-1">
          <h3 class="gp-label">Hidden view sections</h3>
          {#if $interfaceStore.hiddenSections.length > 0}
            <button type="button" class="gp-btn" data-size="sm" onclick={() => interfaceStore.showAllSections()}>Show all sections</button>
          {/if}
        </div>
        <div class="grid grid-cols-2 gap-x-6 gap-y-1">
          {#each Object.values(REGISTERED_VIEWS) as view (view.id)}
            {#each view.sections ?? [] as section (section.id)}
              {@const key = `${view.id}:${section.id}`}
              <Checkbox
                label="{view.label} → {section.label}"
                ariaLabel="Show {view.label} {section.label}"
                checked={!$interfaceStore.hiddenSections.includes(key)}
                onchange={(picked) => interfaceStore.setSectionHidden(view.id, section.id, !picked)}
              />
            {/each}
          {/each}
        </div>
      </div>
    </div>

    <div class="gp-card p-4 flex flex-col gap-4" data-setting="features-views" hidden={!shown("features-views")}>
      <FeatureSettings group="views" />
    </div>
    <div class="gp-card p-4 flex flex-col gap-4" data-setting="features-sections" hidden={!shown("features-sections")}>
      <FeatureSettings group="sections" />
    </div>
    <div class="gp-card p-4 flex flex-col gap-4" data-setting="features-surfaces" hidden={!shown("features-surfaces")}>
      <FeatureSettings group="surfaces" />
    </div>
    <div class="gp-card p-4 flex flex-col gap-4" data-setting="features-hide" hidden={!shown("features-hide")}>
      <FeatureSettings group="hide" />
    </div>
    <div class="gp-card p-4 flex flex-col gap-4" data-setting="features-background" hidden={!shown("features-background")}>
      <FeatureSettings group="background" />
    </div>

    <SettingsDisclosure
      id="mods"
      title="Advanced · Mods & Safe Mode"
      count={1}
      forceOpen={expandedDisclosures.has("mods")}
      hidden={!shown("mods-manager")}
      testid="disclosure-mods"
    >
      <div data-setting="mods-manager" hidden={!shown("mods-manager")}>
        {#if active && activeSubTab === "views"}
          <LazyMount load={loadModsSection} name="Mods manager" />
        {/if}
      </div>
    </SettingsDisclosure>
  </div>

  <div data-settings-subpanel="keybindings" hidden={activeSubTab !== "keybindings"} class="flex flex-col gap-4">
    <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["keybindings-editor"])}>
      <div data-setting="keybindings-editor" hidden={!shown("keybindings-editor")}>
        <KeybindingsSettings mode="editor" />
      </div>
    </section>
    <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["config-portability"])}>
      <div data-setting="config-portability" hidden={!shown("config-portability")}>
        <KeybindingsSettings mode="portability" />
      </div>
    </section>
  </div>

  <div data-settings-subpanel="profiles" hidden={activeSubTab !== "profiles"} class="flex flex-col gap-4">
    <div data-setting="profiles-presets" hidden={!shown("profiles-presets")}>
      {#if active && activeSubTab === "profiles"}
        <LazyMount load={loadProfilesSection} name="Profiles & sync" props={{ part: "presets" }} />
      {/if}
    </div>
    <div data-setting="profiles-portable" hidden={!shown("profiles-portable")}>
      {#if active && activeSubTab === "profiles"}
        <LazyMount load={loadProfilesSection} name="Profiles & sync" props={{ part: "portable" }} />
      {/if}
    </div>
  </div>
</div>
