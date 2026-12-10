<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { Compass, Globe, RefreshCw, Search, Server, X } from "@lucide/svelte";
  import {
    discoverRunnerHosts,
    type DiscoveredHosts,
    type DiscoveredSshHost,
    type DiscoveredTailscalePeer,
  } from "../../runners/client";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { formatError } from "../../ui/formatError";

  let {
    isOpen = false,
    onClose,
    onSelect,
  }: {
    isOpen: boolean;
    onClose: () => void;
    onSelect: (alias: string, label: string) => void;
  } = $props();

  let loading = $state(false);
  let error = $state<string | null>(null);
  let data = $state<DiscoveredHosts | null>(null);
  let query = $state("");

  async function refresh() {
    loading = true;
    error = null;
    try {
      data = await discoverRunnerHosts();
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (isOpen) {
      void refresh();
    }
  });

  function handleKeydown(event: KeyboardEvent) {
    if (isOpen && event.key === "Escape") {
      event.preventDefault();
      onClose();
    }
  }

  const normalizedQuery = $derived(query.trim().toLowerCase());

  const filteredSshHosts = $derived.by((): DiscoveredSshHost[] => {
    const list = data?.ssh_hosts ?? [];
    if (!normalizedQuery) return list;
    return list.filter(
      (h) =>
        h.alias.toLowerCase().includes(normalizedQuery) ||
        (h.hostname?.toLowerCase().includes(normalizedQuery) ?? false) ||
        (h.user?.toLowerCase().includes(normalizedQuery) ?? false),
    );
  });

  const filteredTailscalePeers = $derived.by((): DiscoveredTailscalePeer[] => {
    const list = data?.tailscale_peers ?? [];
    if (!normalizedQuery) return list;
    return list.filter(
      (p) =>
        p.alias.toLowerCase().includes(normalizedQuery) ||
        p.hostname.toLowerCase().includes(normalizedQuery) ||
        (p.dns_name?.toLowerCase().includes(normalizedQuery) ?? false) ||
        p.tailscale_ips.some((ip) => ip.toLowerCase().includes(normalizedQuery)),
    );
  });

  function formatSshDetail(host: DiscoveredSshHost): string {
    const parts: string[] = [];
    if (host.user && host.hostname) {
      parts.push(`${host.user}@${host.hostname}`);
    } else if (host.hostname) {
      parts.push(host.hostname);
    } else if (host.user) {
      parts.push(`user ${host.user}`);
    }
    if (host.port && host.port !== 22) {
      parts.push(`port ${host.port}`);
    }
    if (host.proxy_jump) {
      parts.push(`via ${host.proxy_jump}`);
    }
    return parts.join(" · ");
  }

  function pickSshHost(host: DiscoveredSshHost) {
    onSelect(host.alias, host.alias);
    onClose();
  }

  function pickTailscalePeer(peer: DiscoveredTailscalePeer) {
    onSelect(peer.alias, peer.hostname || peer.alias);
    onClose();
  }
</script>

<svelte:window onkeydown={handleKeydown} />

{#if isOpen}
  <div
    class="gp-scrim bg-black/50 flex justify-end gp-gpu"
    style:z-index={LAYERS.MODAL}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    role="presentation"
    onclick={(event) => {
      if (event.target === event.currentTarget) onClose();
    }}
  >
    <div
      use:trapFocus
      role="dialog"
      aria-modal="true"
      aria-labelledby="runner-discovery-drawer-title"
      class="gp-card w-full max-w-md h-full flex flex-col bg-surface shadow-float overflow-hidden"
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      data-testid="runner-discovery-drawer"
    >
      <header class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40">
        <div class="flex items-center gap-2 min-w-0">
          <Compass size={15} class="text-accent shrink-0" />
          <div class="min-w-0">
            <h2 id="runner-discovery-drawer-title" class="text-sm font-semibold text-textPrimary truncate">
              Discover SSH &amp; Tailscale Hosts
            </h2>
            <p class="text-micro text-textMuted truncate">
              Pick a host to populate the runner form. Host keys are still confirmed before pinning.
            </p>
          </div>
        </div>
        <div class="flex items-center gap-1 shrink-0">
          <button
            type="button"
            class="gp-icon-btn"
            aria-label="Refresh discovered hosts"
            disabled={loading}
            onclick={() => void refresh()}
            data-testid="runner-discovery-refresh"
          >
            <RefreshCw size={13} class={loading ? "animate-spin" : ""} />
          </button>
          <button
            type="button"
            class="gp-icon-btn"
            aria-label="Close host discovery"
            onclick={onClose}
            data-testid="runner-discovery-close"
          >
            <X size={14} />
          </button>
        </div>
      </header>

      <div class="px-4 py-2.5 bg-background/20">
        <div class="relative flex items-center">
          <Search size={12} class="absolute left-2.5 text-textMuted pointer-events-none" />
          <input
            type="text"
            class="gp-field w-full pl-7"
            placeholder="Filter hosts by alias, hostname, or IP…"
            bind:value={query}
            aria-label="Filter discovered hosts"
            data-testid="runner-discovery-filter"
          />
        </div>
      </div>

      <div class="flex-1 overflow-y-auto p-4 flex flex-col gap-4">
        {#if error}
          <div class="gp-notice text-meta" data-tone="danger" role="alert" data-testid="runner-discovery-error">
            {error}
          </div>
        {/if}

        {#if loading && !data}
          <p class="text-meta text-textMuted" data-testid="runner-discovery-loading">
            Scanning SSH config and Tailscale peers…
          </p>
        {:else if data}
          <section class="flex flex-col gap-2" aria-label="SSH config hosts" data-testid="runner-discovery-ssh-section">
            <div class="flex items-center justify-between gap-2">
              <h3 class="gp-label flex items-center gap-1.5">
                <Server size={12} />
                <span>SSH Config ({filteredSshHosts.length})</span>
              </h3>
              {#if data.ssh_truncated}
                <span class="gp-chip" data-tone="warn">Truncated</span>
              {/if}
            </div>

            {#if filteredSshHosts.length === 0}
              <p class="text-meta text-textMuted">
                {data.ssh_hosts.length === 0
                  ? "No concrete Host entries found in ~/.ssh/config or included files."
                  : "No SSH config hosts match that filter."}
              </p>
            {:else}
              <ul class="flex flex-col gap-1.5">
                {#each filteredSshHosts as host (host.alias)}
                  <li>
                    <button
                      type="button"
                      class="gp-card w-full text-left p-2.5 bg-background/50 hover:bg-background/80 flex items-center justify-between gap-2 cursor-pointer"
                      onclick={() => pickSshHost(host)}
                      data-testid="runner-discovery-ssh-item"
                    >
                      <div class="min-w-0">
                        <div class="text-xs font-medium text-textPrimary font-mono truncate">{host.alias}</div>
                        {#if formatSshDetail(host)}
                          <div class="text-micro text-textMuted font-mono truncate">{formatSshDetail(host)}</div>
                        {/if}
                      </div>
                      {#if host.registered}
                        <span
                          class="gp-chip shrink-0"
                          data-tone="ok"
                          title={host.registered_runner_label ? `Registered as ${host.registered_runner_label}` : undefined}
                        >
                          Registered{host.registered_runner_label ? ` · ${host.registered_runner_label}` : ""}
                        </span>
                      {/if}
                    </button>
                  </li>
                {/each}
              </ul>
            {/if}
          </section>

          <section
            class="flex flex-col gap-2"
            aria-label="Tailscale peers"
            data-testid="runner-discovery-tailscale-section"
          >
            <div class="flex items-center justify-between gap-2">
              <h3 class="gp-label flex items-center gap-1.5">
                <Globe size={12} />
                <span>Tailscale Peers ({filteredTailscalePeers.length})</span>
              </h3>
              <span class="gp-chip" data-tone={data.tailscale_available ? "ok" : "neutral"}>
                {data.tailscale_available ? "Connected" : "Unavailable"}
              </span>
            </div>

            {#if !data.tailscale_available}
              <p class="text-meta text-textMuted" data-testid="runner-discovery-tailscale-note">
                {data.tailscale_note ?? "Tailscale is not running; showing SSH config hosts only."}
              </p>
            {:else if filteredTailscalePeers.length === 0}
              <p class="text-meta text-textMuted">
                {data.tailscale_peers.length === 0
                  ? "No Tailscale peers reported by tailscale status."
                  : "No Tailscale peers match that filter."}
              </p>
            {:else}
              <ul class="flex flex-col gap-1.5">
                {#each filteredTailscalePeers as peer (peer.alias)}
                  <li>
                    <button
                      type="button"
                      class="gp-card w-full text-left p-2.5 bg-background/50 hover:bg-background/80 flex items-center justify-between gap-2 cursor-pointer"
                      onclick={() => pickTailscalePeer(peer)}
                      data-testid="runner-discovery-tailscale-item"
                    >
                      <div class="min-w-0">
                        <div class="text-xs font-medium text-textPrimary truncate">
                          {peer.hostname}
                          {#if peer.os}
                            <span class="text-micro text-textMuted font-normal">· {peer.os}</span>
                          {/if}
                        </div>
                        <div class="text-micro text-textMuted font-mono truncate">
                          {peer.dns_name ?? peer.alias}
                          {#if peer.tailscale_ips[0] && peer.tailscale_ips[0] !== (peer.dns_name ?? peer.alias)}
                            · {peer.tailscale_ips[0]}
                          {/if}
                        </div>
                      </div>
                      <div class="flex items-center gap-1 shrink-0">
                        {#if peer.registered}
                          <span
                            class="gp-chip"
                            data-tone="ok"
                            title={peer.registered_runner_label ? `Registered as ${peer.registered_runner_label}` : undefined}
                          >
                            Registered{peer.registered_runner_label ? ` · ${peer.registered_runner_label}` : ""}
                          </span>
                        {/if}
                        <span class="gp-chip" data-tone={peer.online ? "ok" : "neutral"}>
                          {peer.online ? "Online" : "Offline"}
                        </span>
                      </div>
                    </button>
                  </li>
                {/each}
              </ul>
            {/if}
          </section>
        {/if}
      </div>
    </div>
  </div>
{/if}
