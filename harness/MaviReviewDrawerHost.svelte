<script lang="ts">
  import MaviReviewDrawer from "../src/lib/components/mavi/MaviReviewDrawer.svelte";
  import MaviApproval from "../src/lib/components/mavi/MaviApproval.svelte";
  import PolicyActivity from "../src/lib/components/PolicyActivity.svelte";
  import type { ToolItem } from "../src/lib/mavi/types";

  let nowMs = $state(10_000);
  let focusedPane = $state<"a" | "b">("a");
  let viewInert = $state(false);
  let selectedA = $state<string | null>(null);
  let selectedB = $state<string | null>(null);
  let drawerARef: ReturnType<typeof MaviReviewDrawer> | undefined = $state();
  let drawerBRef: ReturnType<typeof MaviReviewDrawer> | undefined = $state();

  let paneAApprovals = $state<ToolItem[]>([]);
  let paneBApprovals = $state<ToolItem[]>([]);
  let answersLog = $state<Array<{ pane: "a" | "b"; requestId: string; decision: "allow" | "deny"; message?: string }>>([]);

  export function setNow(ms: number) {
    nowMs = ms;
  }
  export function advanceNow(deltaMs: number) {
    nowMs += deltaMs;
  }
  export function setFocusedPane(pane: "a" | "b") {
    focusedPane = pane;
  }
  export function setViewInert(inert: boolean) {
    viewInert = inert;
  }
  export function setPaneAApprovals(items: ToolItem[]) {
    paneAApprovals = items;
  }
  export function setPaneBApprovals(items: ToolItem[]) {
    paneBApprovals = items;
  }
  export function getAnswersLog() {
    return answersLog;
  }

  async function handleAnswer(pane: "a" | "b", requestId: string, decision: "allow" | "deny", message?: string) {
    answersLog = [...answersLog, { pane, requestId, decision, message }];
    if (pane === "a") {
      paneAApprovals = paneAApprovals.filter((t) => t.approval?.requestId !== requestId);
    } else {
      paneBApprovals = paneBApprovals.filter((t) => t.approval?.requestId !== requestId);
    }
  }
</script>

<div id="harness-root" class="flex flex-col gap-3 p-3 bg-background text-textPrimary" style="width:1240px; min-height:780px;">
  <div class="gp-view flex gap-3" inert={viewInert} data-testid="harness-mavi-view">
    <!-- Pane A -->
    <section
      class="flex-1 flex flex-col border border-edge rounded-lg bg-surface overflow-hidden"
      data-testid="harness-pane-a"
      data-pane-focused={focusedPane === "a" ? "true" : "false"}
    >
      <header class="px-3 py-2 border-b border-edge text-xs font-medium flex items-center justify-between">
        <span>Pane A — Primary agent</span>
        <button type="button" class="gp-btn" data-size="sm" onclick={() => (focusedPane = "a")}>Focus A</button>
      </header>
      <div class="p-3 space-y-2 flex-1">
        {#each paneAApprovals as tool, idx (tool.approval?.requestId ?? tool.id)}
          <MaviApproval
            {tool}
            root="/workspace/alpha"
            queuePosition={idx + 1}
            queueTotal={paneAApprovals.length}
            onFocusQueue={(reqId) => {
              focusedPane = "a";
              selectedA = reqId;
              drawerARef?.focus();
            }}
          />
        {/each}
      </div>
      {#if paneAApprovals.length > 0}
        <MaviReviewDrawer
          bind:this={drawerARef}
          approvals={paneAApprovals}
          root="/workspace/alpha"
          active={focusedPane === "a" && !viewInert}
          selectedRequestId={selectedA}
          onSelectRequest={(next) => (selectedA = next)}
          onAnswer={(reqId, decision, message) => handleAnswer("a", reqId, decision, message)}
          clock={() => nowMs}
        />
      {/if}
    </section>

    <!-- Pane B -->
    <section
      class="flex-1 flex flex-col border border-edge rounded-lg bg-surface overflow-hidden"
      data-testid="harness-pane-b"
      data-pane-focused={focusedPane === "b" ? "true" : "false"}
    >
      <header class="px-3 py-2 border-b border-edge text-xs font-medium flex items-center justify-between">
        <span>Pane B — Secondary agent</span>
        <button type="button" class="gp-btn" data-size="sm" onclick={() => (focusedPane = "b")}>Focus B</button>
      </header>
      <div class="p-3 space-y-2 flex-1">
        {#each paneBApprovals as tool, idx (tool.approval?.requestId ?? tool.id)}
          <MaviApproval
            {tool}
            root="/workspace/alpha"
            queuePosition={idx + 1}
            queueTotal={paneBApprovals.length}
            onFocusQueue={(reqId) => {
              focusedPane = "b";
              selectedB = reqId;
              drawerBRef?.focus();
            }}
          />
        {/each}
      </div>
      {#if paneBApprovals.length > 0}
        <MaviReviewDrawer
          bind:this={drawerBRef}
          approvals={paneBApprovals}
          root="/workspace/alpha"
          active={focusedPane === "b" && !viewInert}
          selectedRequestId={selectedB}
          onSelectRequest={(next) => (selectedB = next)}
          onAnswer={(reqId, decision, message) => handleAnswer("b", reqId, decision, message)}
          clock={() => nowMs}
        />
      {/if}
    </section>
  </div>

  <div class="border border-edge rounded-lg bg-surface p-2" data-testid="harness-policy-section">
    <PolicyActivity open={true} />
  </div>
</div>
