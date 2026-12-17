<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import {
    Check,
    ChevronLeft,
    ChevronRight,
    Copy,
    FolderGit2,
    KeyRound,
    Plug,
    RefreshCw,
    ShieldCheck,
    UserRound,
    X,
  } from "@lucide/svelte";
  import { copyText } from "../../desktop/clipboard";
  import { invoke } from "../../ipc/invoke";
  import {
    applyWorkspaceMigration,
    planWorkspaceMigration,
    type MigrationApplyReceipt,
    type MigrationParentFolder,
    type MigrationPlan,
  } from "../../settings/platformOps";
  import {
    formatAllMcpServersJson,
    formatMcpServerJson,
    groupMigrationRepos,
    mcpSelectionKey,
    summarizeMigrationDiff,
  } from "../../settings/workspaceImportMerge";
  import { repoStore } from "../../stores/repoStore";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { formatError } from "../../ui/formatError";
  import Checkbox from "../Checkbox.svelte";

  type WizardStep = 1 | 2 | 3 | 4;

  const STEPS: readonly { id: WizardStep; title: string; subtitle: string }[] = [
    { id: 1, title: "1. Detect", subtitle: "Clients & sources" },
    { id: 2, title: "2. Repositories & Trust", subtitle: "Groups & folder trust" },
    { id: 3, title: "3. Profiles & SSH", subtitle: "Waylode profile settings" },
    { id: 4, title: "4. MCP & Confirm", subtitle: "Dry-run diff & apply" },
  ];

  let {
    isOpen = false,
    onClose,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
  } = $props();

  let step = $state<WizardStep>(1);
  let sourceKind = $state("");
  let customPath = $state("");
  let loading = $state(false);
  let applying = $state(false);
  let trustingFolder = $state<string | null>(null);
  let error = $state<string | null>(null);
  let copyNotice = $state<string | null>(null);
  let plan = $state<MigrationPlan | null>(null);
  let receipt = $state<MigrationApplyReceipt | null>(null);

  let selectedRepoPaths = $state<Set<string>>(new Set());
  let selectedProfileIds = $state<Set<string>>(new Set());
  let selectedMcpKeys = $state<Set<string>>(new Set());

  const repoGroups = $derived(plan ? groupMigrationRepos(plan.repositories) : []);
  const diffSummary = $derived(
    plan
      ? summarizeMigrationDiff(plan, selectedRepoPaths, selectedProfileIds, selectedMcpKeys)
      : null,
  );
  const gitClients = $derived(
    plan ? plan.detected_clients.filter((c) => c.kind === "git_client") : [],
  );
  const aiEditors = $derived(
    plan ? plan.detected_clients.filter((c) => c.kind !== "git_client") : [],
  );

  function initializeSelections(nextPlan: MigrationPlan) {
    // Pre-select newly discovered existing repositories; keep profiles and MCP
    // servers explicit opt-in so the user reviews every identity and command.
    const nextRepos = new Set<string>();
    for (const repo of nextPlan.repositories) {
      if (repo.exists && !repo.already_imported) {
        nextRepos.add(repo.path);
      }
    }
    selectedRepoPaths = nextRepos;
    selectedProfileIds = new Set<string>();
    selectedMcpKeys = new Set<string>();
  }

  async function scan() {
    loading = true;
    error = null;
    receipt = null;
    try {
      const next = await planWorkspaceMigration(sourceKind || null, customPath || null);
      plan = next;
      initializeSelections(next);
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (isOpen && !plan && !loading) void scan();
  });

  function toggleSetItem(current: Set<string>, key: string): Set<string> {
    const next = new Set(current);
    if (next.has(key)) next.delete(key);
    else next.add(key);
    return next;
  }

  function selectAllNewProfiles() {
    if (!plan) return;
    const next = new Set<string>();
    for (const item of plan.git_profiles) {
      if (!item.already_imported) next.add(item.profile.id);
    }
    selectedProfileIds = next;
  }

  function selectAllNewMcps() {
    if (!plan) return;
    const next = new Set<string>();
    for (const item of plan.mcp_servers) {
      if (!item.already_imported) next.add(mcpSelectionKey(item));
    }
    selectedMcpKeys = next;
  }

  async function trustParentFolder(folder: MigrationParentFolder) {
    if (!folder.identity || folder.refused || folder.trusted) return;
    trustingFolder = folder.path;
    error = null;
    try {
      const granted = await invoke<boolean>("cmd_grant_trusted_folder", {
        path: folder.path,
        expectedIdentity: folder.identity,
      });
      if (granted && plan) {
        plan = {
          ...plan,
          parent_folders: plan.parent_folders.map((entry) =>
            entry.path === folder.path ? { ...entry, trusted: true } : entry,
          ),
        };
      }
    } catch (err) {
      error = formatError(err);
    } finally {
      trustingFolder = null;
    }
  }

  async function openImportedRepo(path: string) {
    await repoStore.openRepo(path);
    onClose?.();
  }

  async function copyMcpJson(text: string, label: string) {
    try {
      const ok = await copyText(text);
      if (ok) {
        copyNotice = `Copied ${label} JSON to clipboard.`;
      } else {
        error = `Could not copy ${label} JSON to clipboard.`;
      }
    } catch (err) {
      error = formatError(err);
    }
  }

  async function applyMigration() {
    if (!plan) return;
    applying = true;
    error = null;
    try {
      const repositories = plan.repositories
        .filter((r) => selectedRepoPaths.has(r.path))
        .map((r) => ({
          path: r.path,
          name: r.name,
          source: r.source,
          group: r.group,
          exists: r.exists,
          kind: r.kind,
        }));
      const git_profiles = plan.git_profiles
        .filter((p) => selectedProfileIds.has(p.profile.id))
        .map((p) => p.profile);
      const mcp_servers = plan.mcp_servers
        .filter((m) => selectedMcpKeys.has(mcpSelectionKey(m)))
        .map((m) => m.mcp);

      receipt = await applyWorkspaceMigration({
        repositories,
        git_profiles,
        mcp_servers,
      });
    } catch (err) {
      error = formatError(err);
    } finally {
      applying = false;
    }
  }

  function statusTone(status: string): "accent" | "neutral" | "warn" {
    if (status === "new") return "accent";
    if (status === "conflict") return "warn";
    return "neutral";
  }
</script>

{#if isOpen}
  <div
    class="gp-scrim bg-black/50 flex items-center justify-center p-4 gp-gpu"
    style:z-index={LAYERS.MODAL}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
  >
    <div
      use:trapFocus
      role="dialog"
      aria-modal="true"
      aria-labelledby="workspace-importer-title"
      class="gp-card w-full max-w-3xl max-h-[86vh] flex flex-col bg-surface shadow-float overflow-hidden"
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      data-testid="workspace-import-modal"
    >
      <header class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40">
        <div class="min-w-0">
          <h2 id="workspace-importer-title" class="text-sm font-semibold text-textPrimary">
            Guided Migration Wizard
          </h2>
          <p class="text-micro text-textMuted truncate">
            Import from Cursor / VS Code / GitKraken, Tower, Fork, Sublime Merge, GitHub Desktop, and lazygit
          </p>
        </div>
        <button type="button" class="gp-icon-btn" aria-label="Close" onclick={onClose}>
          <X size={14} />
        </button>
      </header>

      <nav
        aria-label="Migration steps"
        class="grid grid-cols-4 gap-1.5 px-4 py-2 bg-background/30"
        data-testid="migration-wizard-steps"
      >
        {#each STEPS as s (s.id)}
          <button
            type="button"
            class="gp-card px-2.5 py-1.5 text-left"
            data-active={step === s.id ? "true" : "false"}
            onclick={() => (step = s.id)}
            data-testid={`migration-step-tab-${s.id}`}
          >
            <div class="text-xs font-medium text-textPrimary truncate">{s.title}</div>
            <div class="text-micro text-textMuted truncate">{s.subtitle}</div>
          </button>
        {/each}
      </nav>

      <div class="flex-1 overflow-y-auto p-4 flex flex-col gap-3">
        {#if error}
          <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
        {/if}
        {#if copyNotice}
          <div class="gp-notice text-micro" data-tone="neutral">{copyNotice}</div>
        {/if}

        {#if step === 1}
          <section class="flex flex-col gap-3" data-testid="migration-step-1">
            <div class="flex items-center gap-2 flex-wrap">
              <select class="gp-select" bind:value={sourceKind} aria-label="Import source">
                <option value="">All sources</option>
                <option value="gitkraken">GitKraken</option>
                <option value="tower">Tower</option>
                <option value="fork">Fork</option>
                <option value="sublime_merge">Sublime Merge</option>
                <option value="github_desktop">GitHub Desktop</option>
                <option value="lazygit">lazygit</option>
                <option value="cursor">Cursor</option>
                <option value="vscode">VS Code (.code-workspace)</option>
                <option value="claude">Claude Code MCP</option>
                <option value="codex">Codex MCP</option>
              </select>
              <input
                type="text"
                class="gp-field flex-1"
                placeholder="Optional .code-workspace, plist, YAML, or config path"
                bind:value={customPath}
                aria-label="Custom workspace file path"
              />
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={loading}
                onclick={() => void scan()}
                data-testid="workspace-import-scan-btn"
              >
                <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
                <span>Preview</span>
              </button>
            </div>

            <div class="gp-notice text-micro" data-tone="neutral">
              Read-only scan: Waylode never modifies external Git client configs, ~/.gitconfig, or ~/.ssh/.
            </div>

            {#if plan}
              {#if plan.warnings.length > 0}
                <div class="gp-notice text-micro" data-tone="warn" data-testid="migration-warnings">
                  {plan.warnings.join(" · ")}
                </div>
              {/if}

              <div class="flex flex-col gap-1.5">
                <h3 class="gp-label">Desktop Git Clients</h3>
                <div class="grid grid-cols-2 sm:grid-cols-3 gap-2">
                  {#each gitClients as client (client.id)}
                    <div
                      class="gp-card p-2.5 bg-background/40 flex flex-col gap-1"
                      data-testid={`detected-client-${client.id}`}
                    >
                      <div class="flex items-center justify-between gap-1">
                        <span class="text-xs font-medium text-textPrimary">{client.label}</span>
                        <span class="gp-chip" data-tone={client.detected ? "accent" : "neutral"}>
                          {client.detected ? "Detected" : "Not found"}
                        </span>
                      </div>
                      <div class="text-micro text-textMuted">
                        {client.repo_count} {client.repo_count === 1 ? "repository" : "repositories"} · {client.profile_count} profiles
                      </div>
                    </div>
                  {/each}
                </div>
              </div>

              <div class="flex flex-col gap-1.5">
                <h3 class="gp-label">AI Editors & Workspaces</h3>
                <div class="grid grid-cols-2 sm:grid-cols-4 gap-2">
                  {#each aiEditors as client (client.id)}
                    <div
                      class="gp-card p-2.5 bg-background/40 flex flex-col gap-1"
                      data-testid={`detected-client-${client.id}`}
                    >
                      <div class="flex items-center justify-between gap-1">
                        <span class="text-xs font-medium text-textPrimary">{client.label}</span>
                        <span class="gp-chip" data-tone={client.detected ? "accent" : "neutral"}>
                          {client.detected ? "Detected" : "Not found"}
                        </span>
                      </div>
                      <div class="text-micro text-textMuted">
                        {client.repo_count} {client.repo_count === 1 ? "repository" : "repositories"} · {client.mcp_count} MCP
                      </div>
                    </div>
                  {/each}
                </div>
              </div>

              <div class="text-micro text-textMuted">
                Scanned: {plan.scanned_sources.join(", ") || "default locations"}
              </div>
            {/if}
          </section>
        {:else if step === 2}
          <section class="flex flex-col gap-3" data-testid="migration-step-2">
            {#if !plan}
              <p class="text-meta text-textMuted">Run Preview in Step 1 to discover repositories.</p>
            {:else}
              {#if plan.parent_folders.length > 0}
                <div class="flex flex-col gap-1.5">
                  <h3 class="gp-label">Parent Folder Trust ({plan.parent_folders.length})</h3>
                  <ul class="flex flex-col gap-1">
                    {#each plan.parent_folders as folder (folder.path)}
                      <li
                        class="gp-card p-2 bg-background/40 flex items-center justify-between gap-2"
                        data-testid="migration-parent-folder-row"
                      >
                        <div class="min-w-0">
                          <div class="text-xs font-medium text-textPrimary truncate flex items-center gap-1.5">
                            <ShieldCheck size={12} class="text-accent shrink-0" />
                            <span class="font-mono truncate">{folder.path}</span>
                            <span class="gp-chip" data-tone={folder.trusted ? "accent" : "neutral"}>
                              {folder.trusted ? "Trusted" : folder.refused ? "Restricted" : "Not trusted"}
                            </span>
                          </div>
                          <div class="text-micro text-textMuted truncate">
                            {folder.repo_count} {folder.repo_count === 1 ? "repository" : "repositories"}
                            {#if folder.refused}
                              · {folder.refused}
                            {/if}
                          </div>
                        </div>
                        {#if !folder.trusted && !folder.refused && folder.identity}
                          <button
                            type="button"
                            class="gp-btn"
                            data-size="sm"
                            disabled={trustingFolder === folder.path}
                            onclick={() => void trustParentFolder(folder)}
                          >
                            {trustingFolder === folder.path ? "Trusting…" : "Trust folder"}
                          </button>
                        {/if}
                      </li>
                    {/each}
                  </ul>
                </div>
              {/if}

              <div class="flex flex-col gap-2">
                <h3 class="gp-label">
                  Deduplicated Repositories ({plan.repositories.length} found · {selectedRepoPaths.size} selected)
                </h3>
                {#if plan.repositories.length === 0}
                  <p class="text-meta text-textMuted">No repositories discovered.</p>
                {:else}
                  {#each repoGroups as bucket (bucket.group)}
                    <div class="flex flex-col gap-1">
                      <div class="text-micro font-medium text-textSecondary">{bucket.group}</div>
                      <ul class="flex flex-col gap-1">
                        {#each bucket.items as repo (repo.path)}
                          <li
                            class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40"
                            data-testid="imported-repo-row"
                          >
                            <div class="flex items-start gap-2 min-w-0 flex-1">
                              <Checkbox
                                ariaLabel={`Select repository ${repo.name}`}
                                checked={selectedRepoPaths.has(repo.path)}
                                onchange={() =>
                                  (selectedRepoPaths = toggleSetItem(selectedRepoPaths, repo.path))}
                              />
                              <div class="min-w-0">
                                <div class="text-xs font-medium text-textPrimary truncate flex items-center gap-1.5">
                                  <FolderGit2 size={12} class="text-accent shrink-0" />
                                  <span>{repo.name}</span>
                                  <span class="gp-chip" data-tone="neutral">{repo.source}</span>
                                  {#if repo.kind}
                                    <span class="gp-chip" data-tone="neutral">{repo.kind}</span>
                                  {/if}
                                  <span class="gp-chip" data-tone={statusTone(repo.status)}>
                                    {repo.status}
                                  </span>
                                </div>
                                <div class="text-micro text-textMuted font-mono truncate">
                                  {repo.path}
                                </div>
                              </div>
                            </div>
                            <button
                              type="button"
                              class="gp-btn"
                              data-size="sm"
                              disabled={!repo.exists}
                              onclick={() => void openImportedRepo(repo.path)}
                            >
                              {repo.exists ? "Open" : "Missing"}
                            </button>
                          </li>
                        {/each}
                      </ul>
                    </div>
                  {/each}
                {/if}
              </div>
            {/if}
          </section>
        {:else if step === 3}
          <section class="flex flex-col gap-3" data-testid="migration-step-3">
            <div class="gp-notice text-micro" data-tone="neutral">
              Opt-in only: Selected Git author identities and validated SSH key path references are saved only in Waylode-owned profile settings. Waylode never edits ~/.gitconfig or ~/.ssh/ and never stores private key contents or passphrases.
            </div>
            {#if !plan || plan.git_profiles.length === 0}
              <p class="text-meta text-textMuted">No Git author profiles or SSH references discovered.</p>
            {:else}
              <div class="flex items-center justify-between gap-2">
                <h3 class="gp-label">
                  Discovered Git Profiles & SSH References ({plan.git_profiles.length})
                </h3>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  onclick={selectAllNewProfiles}
                >
                  Select all new
                </button>
              </div>
              <ul class="flex flex-col gap-1.5">
                {#each plan.git_profiles as item (item.profile.id)}
                  <li
                    class="gp-card p-2.5 bg-background/40 flex items-start justify-between gap-2"
                    data-testid="imported-profile-row"
                  >
                    <div class="flex items-start gap-2 min-w-0 flex-1">
                      <Checkbox
                        ariaLabel={`Import Git profile ${item.profile.name}`}
                        checked={selectedProfileIds.has(item.profile.id)}
                        onchange={() =>
                          (selectedProfileIds = toggleSetItem(selectedProfileIds, item.profile.id))}
                      />
                      <div class="min-w-0 flex flex-col gap-0.5">
                        <div class="text-xs font-medium text-textPrimary flex items-center gap-1.5 flex-wrap">
                          <UserRound size={12} class="text-accent shrink-0" />
                          <span>{item.profile.name}</span>
                          <span class="gp-chip" data-tone="neutral">{item.profile.source}</span>
                          <span class="gp-chip" data-tone={statusTone(item.status)}>
                            {item.status}
                          </span>
                        </div>
                        {#if item.profile.author_name || item.profile.author_email}
                          <div class="text-micro text-textSecondary">
                            {item.profile.author_name ?? "Unnamed"}
                            {#if item.profile.author_email}
                              &lt;{item.profile.author_email}&gt;
                            {/if}
                          </div>
                        {/if}
                        {#if item.profile.ssh_key_path || item.profile.use_ssh_agent !== null}
                          <div class="text-micro text-textMuted font-mono flex items-center gap-1.5 flex-wrap">
                            <KeyRound size={11} class="shrink-0" />
                            {#if item.profile.ssh_key_path}
                              <span class="truncate">{item.profile.ssh_key_path}</span>
                              <span class="gp-chip" data-tone={item.profile.ssh_key_exists ? "accent" : "warn"}>
                                {item.profile.ssh_key_exists ? "Key path found" : "Path missing"}
                              </span>
                            {/if}
                            {#if item.profile.use_ssh_agent}
                              <span class="gp-chip" data-tone="neutral">SSH agent</span>
                            {/if}
                          </div>
                        {/if}
                      </div>
                    </div>
                  </li>
                {/each}
              </ul>
            {/if}
          </section>
        {:else if step === 4}
          <section class="flex flex-col gap-3" data-testid="migration-step-4">
            {#if !plan}
              <p class="text-meta text-textMuted">Run Preview in Step 1 first.</p>
            {:else}
              <div class="flex items-center justify-between gap-2 flex-wrap">
                <h3 class="gp-label">
                  Discovered MCP Servers ({plan.mcp_servers.length})
                </h3>
                {#if plan.mcp_servers.length > 0}
                  <div class="flex items-center gap-1.5">
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={selectAllNewMcps}
                    >
                      Select all new
                    </button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() =>
                        void copyMcpJson(
                          formatAllMcpServersJson(plan?.mcp_servers.map((m) => m.mcp) ?? []),
                          "all MCP servers",
                        )}
                    >
                      <Copy size={11} />
                      <span>Copy all MCP JSON</span>
                    </button>
                  </div>
                {/if}
              </div>

              {#if plan.mcp_servers.length === 0}
                <p class="text-meta text-textMuted">No MCP server definitions discovered.</p>
              {:else}
                <ul class="flex flex-col gap-1.5 max-h-44 overflow-y-auto">
                  {#each plan.mcp_servers as item (mcpSelectionKey(item))}
                    {@const key = mcpSelectionKey(item)}
                    <li
                      class="gp-card p-2 bg-background/40 flex items-center justify-between gap-2"
                      data-testid="imported-mcp-row"
                    >
                      <div class="flex items-start gap-2 min-w-0 flex-1">
                        <Checkbox
                          ariaLabel={`Import MCP server ${item.conflict_safe_name}`}
                          checked={selectedMcpKeys.has(key)}
                          onchange={() => (selectedMcpKeys = toggleSetItem(selectedMcpKeys, key))}
                        />
                        <div class="min-w-0">
                          <div class="text-xs font-medium text-textPrimary flex items-center gap-1.5 flex-wrap">
                            <Plug size={12} class="text-accent shrink-0" />
                            <span>{item.conflict_safe_name}</span>
                            <span class="gp-chip" data-tone="neutral">{item.mcp.source}</span>
                            <span class="gp-chip" data-tone={statusTone(item.status)}>
                              {item.status}
                            </span>
                          </div>
                          <div class="text-micro text-textMuted font-mono truncate">
                            {item.mcp.command} {item.mcp.args.join(" ")}
                          </div>
                          {#if item.conflict_reason}
                            <div class="text-micro text-textSecondary">{item.conflict_reason}</div>
                          {/if}
                        </div>
                      </div>
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        onclick={() =>
                          void copyMcpJson(
                            formatMcpServerJson(item.mcp, item.conflict_safe_name),
                            item.conflict_safe_name,
                          )}
                      >
                        <Copy size={11} />
                        <span>Copy JSON</span>
                      </button>
                    </li>
                  {/each}
                </ul>
              {/if}

              {#if diffSummary}
                <div class="gp-card p-3 bg-background/40 flex flex-col gap-1.5" data-testid="migration-dry-run-diff">
                  <h3 class="gp-label">Dry-Run Diff Before Write</h3>
                  <div class="text-xs text-textPrimary">
                    Planned writes: {diffSummary.newRepos} new repositories · {diffSummary.newProfiles} new profiles · {diffSummary.newMcps + diffSummary.conflictMcps} MCP servers
                    {#if diffSummary.conflictMcps > 0}
                      ({diffSummary.conflictMcps} conflict-safe rename{diffSummary.conflictMcps === 1 ? "" : "s"})
                    {/if}
                  </div>
                  <div class="text-micro text-textMuted">
                    Unchanged (skipped): {diffSummary.unchangedRepos} repositories · {diffSummary.unchangedProfiles} profiles · {diffSummary.unchangedMcps} MCP servers
                  </div>
                  <div class="text-micro text-textMuted font-mono">
                    Tier-A staging targets: {plan.tier_a_targets.join(", ")}
                  </div>
                  <div class="text-micro text-textMuted font-mono">
                    Tier-B staging target: {plan.tier_b_targets.join(", ")}
                  </div>
                  <div class="text-micro text-textMuted">
                    Staging contract: Apply saves your selection into Waylode-owned Tier-A/Tier-B files without editing external configs or running MCP commands automatically. Open repositories from Step 2 or copy MCP JSON above to activate them in your client.
                  </div>
                </div>
              {/if}

              {#if receipt}
                <div class="gp-card p-3 bg-background/40 flex flex-col gap-1" data-testid="workspace-import-receipt">
                  <div class="text-xs font-semibold text-textPrimary flex items-center gap-1.5">
                    <Check size={13} class="text-accent" />
                    <span>Migration Receipt</span>
                  </div>
                  <div class="text-micro text-textSecondary">
                    Staged: {receipt.applied_repos.length} repositories · {receipt.applied_profiles.length} profiles · {receipt.applied_mcps.length} MCP servers
                  </div>
                  <div class="text-micro text-textMuted">
                    Skipped (unchanged): {receipt.skipped_repos.length} repositories · {receipt.skipped_profiles.length} profiles · {receipt.skipped_mcps.length} MCP servers
                  </div>
                  <div class="text-micro text-textMuted">
                    Entries are staged in Waylode config files and inactive until opened (Step 2) or copied into your active MCP client configuration.
                  </div>
                  {#if receipt.conflicts.length > 0}
                    <div class="text-micro text-textSecondary">
                      Conflict-safe renames: {receipt.conflicts.join(", ")}
                    </div>
                  {/if}
                  {#if receipt.warnings.length > 0}
                    <div class="gp-notice text-micro" data-tone="warn">
                      {receipt.warnings.join(" · ")}
                    </div>
                  {/if}
                </div>
              {/if}
            {/if}
          </section>
        {/if}
      </div>

      <footer class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={step === 1}
          onclick={() => (step = Math.max(1, step - 1) as WizardStep)}
        >
          <ChevronLeft size={12} />
          <span>Back</span>
        </button>

        <div class="flex items-center gap-2">
          {#if step < 4}
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              onclick={() => (step = Math.min(4, step + 1) as WizardStep)}
              data-testid="migration-next-btn"
            >
              <span>Next</span>
              <ChevronRight size={12} />
            </button>
          {:else}
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={applying || !plan || (diffSummary?.totalChanges ?? 0) === 0}
              onclick={() => void applyMigration()}
              data-testid="workspace-import-apply-btn"
            >
              <Check size={12} />
              <span>{applying ? "Applying…" : "Apply Migration"}</span>
            </button>
          {/if}
        </div>
      </footer>
    </div>
  </div>
{/if}
