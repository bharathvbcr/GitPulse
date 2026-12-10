<script lang="ts">
  import { untrack } from "svelte";
  import { interfaceStore } from "../../stores/interfaceStore";
  import type { GraphWidthMode } from "../../graph/graphLayout";
  import type { RefScope } from "../../graph/refScope";
  import type { SettingsSubTabId } from "../../ui/settingsSections";
  import {
    TAB_WIDTHS,
    type DiffLayout,
    type TabWidth,
  } from "../../ui/codeDisplay";
  import {
    EDITOR_SEGMENT_OPTIONS,
    isCustomEditorChoice,
    isEditorPreset,
    type EditorSegmentValue,
  } from "../../desktop/editorChoice";
  import SettingToggle from "../SettingToggle.svelte";
  import SettingSegment from "../SettingSegment.svelte";
  import GlobalCleaner from "../GlobalCleaner.svelte";
  import HygieneDefaultsPanel from "../HygieneDefaultsPanel.svelte";

  let {
    active = false,
    activeSubTab = "graph",
    shown,
  }: {
    active?: boolean;
    activeSubTab?: SettingsSubTabId;
    shown: (id: string) => boolean;
  } = $props();

  const any = (ids: readonly string[]): boolean => ids.some(shown);

  let customEditorSelected = $state(isCustomEditorChoice($interfaceStore.preferredEditor));
  let customEditorTemplate = $state(
    isCustomEditorChoice($interfaceStore.preferredEditor)
      ? $interfaceStore.preferredEditor.custom
      : "",
  );

  $effect(() => {
    const pref = $interfaceStore.preferredEditor;
    if (isCustomEditorChoice(pref)) {
      customEditorSelected = true;
      customEditorTemplate = pref.custom;
    } else if (!untrack(() => customEditorSelected)) {
      customEditorTemplate = "";
    }
  });

  const selectedEditorSegment = $derived<EditorSegmentValue>(
    isCustomEditorChoice($interfaceStore.preferredEditor) || customEditorSelected
      ? "custom"
      : $interfaceStore.preferredEditor,
  );

  function selectEditorSegment(next: EditorSegmentValue) {
    if (next === "custom") {
      customEditorSelected = true;
      if (customEditorTemplate.trim().length > 0) {
        interfaceStore.setPreferredEditor({ custom: customEditorTemplate.trim() });
      }
      return;
    }
    customEditorSelected = false;
    customEditorTemplate = "";
    if (isEditorPreset(next)) {
      interfaceStore.setPreferredEditor(next);
    }
  }

  function updateCustomEditorTemplate(value: string) {
    customEditorTemplate = value;
    customEditorSelected = true;
    if (value.trim().length > 0) {
      interfaceStore.setPreferredEditor({ custom: value.trim() });
    }
  }

  const GRAPH_WIDTH_OPTIONS: readonly { value: GraphWidthMode; label: string; title: string }[] = [
    { value: "balanced", label: "Balanced", title: "Balanced width keeps commit messages prominent" },
    { value: "wide", label: "Wide", title: "Wide graph viewport with more visible branch lanes" },
    { value: "full", label: "Full", title: "Use all safe graph space while preserving commit details" },
  ];

  const REF_SCOPE_OPTIONS: readonly { value: RefScope; label: string; title: string }[] = [
    {
      value: "named",
      label: "Named refs",
      title:
        "Branches, remote-tracking branches, tags and HEAD — every lane carries a name you can read",
    },
    {
      value: "all",
      label: "All refs",
      title:
        "Also walk custom namespaces (agent checkpoints, prefetch mirrors, CI pull refs); they are labelled by their full ref path",
    },
  ];

  const DIFF_LAYOUT_OPTIONS: readonly { value: DiffLayout; label: string; title: string }[] = [
    {
      value: "unified",
      label: "Unified",
      title: "One column of +/- rows; best for reading long lines",
    },
    {
      value: "split",
      label: "Split",
      title: "Old beside new; best for comparing two versions side by side",
    },
  ];

  const TAB_WIDTH_OPTIONS: readonly { value: string; label: string; title: string }[] =
    TAB_WIDTHS.map((width) => ({
      value: String(width),
      label: String(width),
      title: `Render a tab as ${width} columns`,
    }));
</script>

<div class="flex flex-col gap-4">
  <div data-settings-subpanel="graph" hidden={activeSubTab !== "graph"} class="flex flex-col gap-4">
    <section class="gp-card p-4 flex flex-col gap-4" hidden={!any(["graph-width", "ref-scope"])}>
      <h3 class="gp-label">Graph</h3>
      <div data-setting="graph-width" hidden={!shown("graph-width")}>
        <div class="text-textPrimary text-meta font-medium mb-2">Width</div>
        <SettingSegment
          ariaLabel="Graph width"
          options={GRAPH_WIDTH_OPTIONS}
          value={$interfaceStore.graphWidthMode}
          onselect={(mode) => interfaceStore.setGraphWidthMode(mode)}
        />
      </div>
      <div data-setting="ref-scope" hidden={!shown("ref-scope")}>
        <div class="text-textPrimary text-meta font-medium mb-2">Refs drawn</div>
        <SettingSegment
          ariaLabel="Refs drawn"
          options={REF_SCOPE_OPTIONS}
          value={$interfaceStore.graphRefScope}
          onselect={(scope) => interfaceStore.setGraphRefScope(scope)}
        />
        <p class="text-textMuted text-micro mt-1.5">
          Namespaces outside branches, remotes and tags — agent turn
          checkpoints, prefetch mirrors, CI pull refs — can add dozens of
          branches nothing in the UI can name. They are left out by default,
          and whatever is left out is named above the graph rather than
          silently dropped.
        </p>
      </div>
    </section>
    <section class="gp-card p-4 flex flex-col gap-1" hidden={!any(["graph-avatars", "github-avatars"])}>
      <h3 class="gp-label mb-1">Authors</h3>
      <div data-setting="graph-avatars" hidden={!shown("graph-avatars")}>
        <SettingToggle
          label="Author avatars"
          description="Initial badges beside the branches in the graph."
          ariaLabel="Show author avatars in the commit graph"
          checked={$interfaceStore.showGraphAvatars}
          onchange={(next) => interfaceStore.setShowGraphAvatars(next)}
        />
      </div>
      <div data-setting="github-avatars" hidden={!shown("github-avatars")}>
        <SettingToggle
          label="Show GitHub profile pictures"
          description="On by default. When a repository has a GitHub remote, Waylode asks GitHub through the GitHub CLI which account each commit email belongs to, and loads profile pictures from avatars.githubusercontent.com. Commits made with a GitHub noreply address load their picture directly from there. Off shows initials only and makes no requests."
          ariaLabel="Show GitHub profile pictures for commit authors"
          checked={$interfaceStore.showGithubAvatars}
          onchange={(next) => interfaceStore.setShowGithubAvatars(next)}
        />
      </div>
    </section>
  </div>

  <div data-settings-subpanel="diff" hidden={activeSubTab !== "diff"} class="flex flex-col gap-4">
    <section
      class="gp-card p-4 flex flex-col gap-3"
      hidden={!any(["diff-layout", "diff-wrap", "diff-syntax", "diff-whitespace"])}
    >
      <div>
        <h3 class="gp-label">Opening a diff</h3>
        <p class="text-textMuted text-micro mt-1">
          These set what a diff <em>opens</em> as. The toolbar above each diff
          still switches the file in front of you; what changes here is where it
          starts, which used to reset on every file.
        </p>
      </div>

      <div data-setting="diff-layout" hidden={!shown("diff-layout")} class="pb-1">
        <div class="text-textPrimary text-meta font-medium mb-2">Default layout</div>
        <SettingSegment
          ariaLabel="Default diff layout"
          options={DIFF_LAYOUT_OPTIONS}
          value={$interfaceStore.diffLayout}
          onselect={(layout) => interfaceStore.setDiffLayout(layout)}
        />
      </div>

      <div class="flex flex-col gap-1">
        <div data-setting="diff-wrap" hidden={!shown("diff-wrap")}>
          <SettingToggle
            label="Wrap long lines"
            description="Reflows instead of scrolling sideways. Wrapping is only offered on diffs under 4,000 rows — beyond that the rows stay fixed-height so the list can stay windowed."
            ariaLabel="Open diffs with word wrap on"
            checked={$interfaceStore.diffWordWrap}
            onchange={(next) => interfaceStore.setDiffWordWrap(next)}
          />
        </div>
        <div data-setting="diff-syntax" hidden={!shown("diff-syntax")}>
          <SettingToggle
            label="Syntax highlighting"
            description="Language coloring inside diff rows. Turning it off makes very large diffs cheaper to scroll."
            ariaLabel="Open diffs with syntax highlighting on"
            checked={$interfaceStore.diffSyntaxHighlight}
            onchange={(next) => interfaceStore.setDiffSyntaxHighlight(next)}
          />
        </div>
        <div data-setting="diff-whitespace" hidden={!shown("diff-whitespace")}>
          <SettingToggle
            label="Ignore whitespace"
            description="Hides whitespace-only changes in newly opened repositories. Staging still applies the real bytes, so a hidden change is hidden from reading, never from the commit."
            ariaLabel="Open repositories with whitespace-only changes ignored"
            checked={$interfaceStore.diffIgnoreWhitespace}
            onchange={(next) => interfaceStore.setDiffIgnoreWhitespace(next)}
          />
        </div>
      </div>
    </section>

    <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["tab-width", "preferred-editor"])}>
      <h3 class="gp-label">Code display</h3>
      <div data-setting="tab-width" hidden={!shown("tab-width")}>
        <div class="text-textPrimary text-meta font-medium mb-2">Tab width</div>
        <SettingSegment
          ariaLabel="Tab width"
          options={TAB_WIDTH_OPTIONS}
          value={String($interfaceStore.tabWidth)}
          onselect={(width) =>
            interfaceStore.setTabWidth(Number(width) as TabWidth)}
        />
        <p class="text-textMuted text-micro mt-1.5">
          Columns a literal tab advances to, in the diff, the file viewer,
          blame and the conflict editor. Display only — Waylode never
          rewrites the bytes in the file.
        </p>
      </div>
      <div data-setting="preferred-editor" hidden={!shown("preferred-editor")}>
        <div class="text-textPrimary text-meta font-medium mb-2">External editor</div>
        <select
          aria-label="External editor"
          data-testid="preferred-editor-select"
          class="gp-select"
          value={selectedEditorSegment}
          onchange={(e) => selectEditorSegment((e.currentTarget as HTMLSelectElement).value as EditorSegmentValue)}
        >
          {#each EDITOR_SEGMENT_OPTIONS as option (option.value)}
            <option value={option.value}>{option.label}</option>
          {/each}
        </select>
        {#if selectedEditorSegment === "custom"}
          <div class="mt-2 space-y-1">
            <input
              type="text"
              aria-label="Custom editor command template"
              data-testid="preferred-editor-custom-input"
              class="gp-field w-full font-mono text-meta"
              placeholder="nvim --server /tmp/nvim.pipe --remote +&#123;line&#125; &#123;file&#125;"
              value={customEditorTemplate}
              oninput={(e) => updateCustomEditorTemplate((e.currentTarget as HTMLInputElement).value)}
            />
            <p class="text-textMuted text-micro">
              Supports placeholders for file, line, column, and repository root (<code>&#123;file&#125;</code>, <code>&#123;line&#125;</code>, <code>&#123;col&#125;</code>).
            </p>
          </div>
        {/if}
        <p class="text-textMuted text-micro mt-1.5">
          Where Open in editor sends a file, at the selected line when there is
          one. Auto tries installed editors in order; a chosen editor that is not installed
          returns an error rather than substituting another.
        </p>
      </div>
    </section>
  </div>

  <div data-settings-subpanel="analysis" hidden={activeSubTab !== "analysis"} class="flex flex-col gap-4">
    <section
      class="gp-card p-4 flex flex-col gap-1"
      hidden={!any(["auto-github-alerts", "auto-coverage"])}
    >
      <h3 class="gp-label mb-1">When a repository opens</h3>
      <div data-setting="auto-github-alerts" hidden={!shown("auto-github-alerts")}>
        <SettingToggle
          label="Check GitHub alerts on launch"
          description="On by default. When a repository opens, Waylode uses the GitHub CLI, its credentials, and the network to fetch Dependabot and code scanning alerts. Critical and high findings raise a warning. A check that did not run is listed in Health, never toasted as an all-clear."
          ariaLabel="Automatically check GitHub Dependabot and code scanning alerts when a repository opens"
          checked={$interfaceStore.autoScanGithubAlerts}
          onchange={(next) => interfaceStore.setAutoScanGithubAlerts(next)}
        />
      </div>
      <div data-setting="auto-coverage" hidden={!shown("auto-coverage")}>
        <SettingToggle
          label="Generate coverage automatically"
          description="Off by default. When on, opening a repository with missing coverage runs its test suites once per session — minutes of CPU on a large repository — and writes coverage artifacts into the working tree. A run that only completes because files were excluded is always labelled, never reported as a clean result."
          ariaLabel="Automatically generate coverage for repositories that have none"
          checked={$interfaceStore.autoRunCoverage}
          onchange={(next) => interfaceStore.setAutoRunCoverage(next)}
        />
      </div>
    </section>
  </div>

  <div data-settings-subpanel="hygiene" hidden={activeSubTab !== "hygiene"} class="flex flex-col gap-4">
    <div class="gp-card p-4" data-setting="hygiene-defaults" hidden={!shown("hygiene-defaults")}>
      {#if active && activeSubTab === "hygiene"}<HygieneDefaultsPanel />{/if}
    </div>
    <div class="gp-card p-4" data-setting="global-cleaner" hidden={!shown("global-cleaner")}>
      <GlobalCleaner active={active && activeSubTab === "hygiene"} />
    </div>
  </div>
</div>
