import { tick } from "svelte";
import { get } from "svelte/store";
import { interfaceStore } from "../src/lib/stores/interfaceStore";
import { repoStore } from "../src/lib/stores/repoStore";
import { themeStore } from "../src/lib/stores/themeStore";
import { createChecks } from "./checks";
import type { PopoutHarnessState } from "./popout";

export interface PopoutCheckContext {
  state: PopoutHarnessState;
  setRoute: (search: string) => void;
  reportUrl: string;
}

async function waitFor(predicate: () => boolean, label: string, timeoutMs = 8000): Promise<void> {
  const start = performance.now();
  while (!predicate()) {
    if (performance.now() - start > timeoutMs) {
      throw new Error(`Timed out waiting for ${label} after ${timeoutMs}ms`);
    }
    await tick();
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  await tick();
  await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
}

async function settleFrames(count = 3): Promise<void> {
  await tick();
  for (let i = 0; i < count; i += 1) {
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
  }
}

export async function runPopoutChecks({ state, setRoute, reportUrl }: PopoutCheckContext): Promise<void> {
  const { results, check, stopped } = createChecks();
  const resultEl = document.getElementById("result");

  try {
    interfaceStore.setTerminalGpu(false);
    themeStore.setTheme("dark");
    await settleFrames();

    // 1. Invalid / empty query routes render nothing and emit no errors.
    setRoute("?popout=unknown&repo=/workspace/alpha");
    await settleFrames();
    check(
      "invalid popout kind renders no header",
      () => document.querySelector('[data-testid="popout-header"]') === null,
    );
    check(
      "invalid popout kind renders no main pane",
      () => document.querySelector('[data-testid="popout-stage"] main') === null,
    );

    setRoute("");
    await settleFrames();
    check(
      "missing popout query renders no header",
      () => document.querySelector('[data-testid="popout-header"]') === null,
    );

    // 2. Detached Diff route with explicit repo path.
    const diffRepo = "/workspace/alpha";
    setRoute(`?popout=diff&repo=${encodeURIComponent(diffRepo)}`);
    await waitFor(
      () => document.querySelector('[data-testid="popout-header"]') !== null,
      "diff popout header",
    );

    const diffHeader = document.querySelector<HTMLElement>('[data-testid="popout-header"]');
    check("diff route renders popout header", () => diffHeader !== null);
    check(
      "diff header carries banner landmark role",
      () => diffHeader?.getAttribute("role") === "banner",
    );
    check(
      "diff header carries data-tauri-drag-region attribute",
      () => diffHeader?.hasAttribute("data-tauri-drag-region") === true,
    );
    check(
      "diff header displays Detached Diff title",
      () => diffHeader?.textContent?.includes("Detached Diff") === true,
      () => diffHeader?.textContent,
    );
    check(
      "diff header displays requested repository path",
      () => diffHeader?.textContent?.includes(diffRepo) === true,
      () => diffHeader?.textContent,
    );

    const headerRect = diffHeader!.getBoundingClientRect();
    check(
      "diff header maintains 36px (h-9) height geometry",
      () => Math.abs(headerRect.height - 36) <= 1,
      () => headerRect.height,
    );
    check(
      "diff header spans the viewport width without collapsing",
      () => headerRect.width >= 300 && diffHeader!.scrollWidth <= diffHeader!.clientWidth + 1,
      () => `${headerRect.width} / scrollWidth=${diffHeader!.scrollWidth}`,
    );

    await waitFor(
      () => state.resolveRepoCalls.includes(diffRepo) && get(repoStore).currentPath === diffRepo,
      "repoStore.openRepo for diff route",
    );
    check(
      "diff route calls repoStore.openRepo via cmd_resolve_repo",
      () => state.resolveRepoCalls.includes(diffRepo),
      () => JSON.stringify(state.resolveRepoCalls),
    );
    check(
      "repoStore.currentPath matches opened popout repository",
      () => get(repoStore).currentPath === diffRepo,
      () => get(repoStore).currentPath,
    );

    const diffMain = document.querySelector<HTMLElement>('[data-testid="popout-stage"] main');
    check("diff route renders main flex container", () => diffMain !== null);
    const mainRect = diffMain!.getBoundingClientRect();
    check(
      "diff main container fills remaining height below header",
      () => mainRect.top >= headerRect.bottom - 1 && mainRect.height > 200,
      () => `top=${mainRect.top}, headerBottom=${headerRect.bottom}, height=${mainRect.height}`,
    );

    // Wait for LazyView to finish loading DiffViewer.svelte (skeleton disappears).
    await waitFor(
      () => document.querySelector('[aria-label="Loading Detached Diff"]') === null,
      "LazyView Detached Diff resolution",
    );
    check(
      "diff route lazily resolves DiffViewer without staying on skeleton",
      () => document.querySelector('[aria-label="Loading Detached Diff"]') === null,
    );
    check(
      "diff route does not display a LazyView load alert",
      () => document.querySelector('[data-testid="popout-stage"] main [role="alert"]') === null,
    );

    // Select the modified file so DiffViewer fetches and renders the fixture patch.
    await repoStore.selectFileDiff("src/popout-fixture.ts", false);
    await waitFor(
      () => state.diffCalls.length > 0 && (diffMain?.textContent?.includes("synced") ?? false),
      "DiffViewer patch render",
    );
    check(
      "DiffViewer fetches and renders fixture diff content inside PopoutShell",
      () => state.diffCalls.length > 0 && (diffMain?.textContent?.includes("synced") ?? false),
      () => `diffCalls=${state.diffCalls.length}`,
    );

    // 3. Diff route without explicit repo query falls back to repoStore.currentPath.
    const resolveCountBeforeFallback = state.resolveRepoCalls.length;
    setRoute("?popout=diff");
    await waitFor(
      () => document.querySelector('[data-testid="popout-header"]') !== null,
      "diff fallback header",
    );
    await settleFrames();
    const fallbackHeader = document.querySelector<HTMLElement>('[data-testid="popout-header"]');
    check(
      "diff route without repo param falls back to repoStore.currentPath in header",
      () => fallbackHeader?.textContent?.includes(diffRepo) === true,
      () => fallbackHeader?.textContent,
    );
    check(
      "diff route without repo param does not trigger redundant openRepo calls",
      () => state.resolveRepoCalls.length === resolveCountBeforeFallback,
      () => `${resolveCountBeforeFallback} -> ${state.resolveRepoCalls.length}`,
    );

    // 4. Detached Terminal route with explicit repo path (same repo already open).
    const resolveCountBeforeSameRepo = state.resolveRepoCalls.length;
    setRoute(`?popout=terminal&repo=${encodeURIComponent(diffRepo)}`);
    await waitFor(
      () => document.querySelector('[data-testid="popout-header"]')?.textContent?.includes("Detached Terminal") === true,
      "terminal popout header",
    );
    const termHeader = document.querySelector<HTMLElement>('[data-testid="popout-header"]');
    check(
      "terminal route displays Detached Terminal title",
      () => termHeader?.textContent?.includes("Detached Terminal") === true,
      () => termHeader?.textContent,
    );
    check(
      "terminal header preserves data-tauri-drag-region attribute",
      () => termHeader?.hasAttribute("data-tauri-drag-region") === true,
    );
    check(
      "terminal header displays repository path",
      () => termHeader?.textContent?.includes(diffRepo) === true,
      () => termHeader?.textContent,
    );
    check(
      "terminal route skips redundant openRepo when repoStore.currentPath already matches",
      () => state.resolveRepoCalls.length === resolveCountBeforeSameRepo,
      () => `${resolveCountBeforeSameRepo} -> ${state.resolveRepoCalls.length}`,
    );

    await waitFor(
      () => document.querySelector('[aria-label="Loading Detached Terminal"]') === null,
      "LazyView Detached Terminal resolution",
    );
    check(
      "terminal route lazily resolves TerminalPanel without load alert",
      () =>
        document.querySelector('[aria-label="Loading Detached Terminal"]') === null &&
        document.querySelector('[data-testid="popout-stage"] main [role="alert"]') === null,
    );

    await waitFor(() => state.spawnCalls.length > 0, "cmd_terminal_spawn from Detached Terminal");
    const spawned = state.spawnCalls[0];
    check(
      "terminal route spawns a PTY session for the popout repoPath",
      () => spawned?.repoPath === diffRepo,
      () => JSON.stringify(spawned),
    );

    // Wait for xterm to mount and render the initial spawn banner before pushing additional output.
    const terminalRowsText = () =>
      [...document.querySelectorAll(".xterm-rows > div")]
        .map((row) => row.textContent ?? "")
        .join("\n");
    await waitFor(
      () => terminalRowsText().includes("popout terminal ready"),
      "detached terminal initial banner render",
    );

    // Push additional output over the tauriMocks Channel and confirm xterm renders it.
    const pushed = state.pushTerminalOutput(spawned.id, "popout-channel-ok\r\n");
    await waitFor(
      () => terminalRowsText().includes("popout-channel-ok"),
      "detached terminal rendered pushed output",
    );
    check(
      "tauriMocks pushOutput delivers and renders bytes in the detached terminal",
      () => pushed === true && terminalRowsText().includes("popout-channel-ok"),
      () => terminalRowsText().trim().slice(0, 200),
    );
    await settleFrames(4);
    const termMain = document.querySelector<HTMLElement>('[data-testid="popout-stage"] main');
    const termMainRect = termMain!.getBoundingClientRect();
    check(
      "terminal main pane retains non-collapsed layout geometry",
      () => termMainRect.height > 200 && termMainRect.width > 300,
      () => `${termMainRect.width}x${termMainRect.height}`,
    );

    // Emit terminal exit via tauriMocks and confirm no crash occurs.
    await state.emitTerminalExit(spawned.id, 0);
    await settleFrames(4);

    // 5. Light theme toggle preserves popout header geometry and drag region.
    themeStore.setTheme("light");
    await settleFrames();
    const lightHeaderRect = termHeader!.getBoundingClientRect();
    check(
      "light theme keeps popout header height at 36px",
      () => Math.abs(lightHeaderRect.height - 36) <= 1,
      () => lightHeaderRect.height,
    );
    themeStore.setTheme("dark");
    await settleFrames();

    // 6. Clean runtime and IPC contract checks.
    check(
      "zero unexpected Tauri IPC commands invoked during popout flows",
      () => state.unexpected.length === 0,
      () => JSON.stringify(state.unexpected),
    );
    check(
      "zero unhandled runtime errors or promise rejections",
      () => state.crashes.length === 0,
      () => JSON.stringify(state.crashes),
    );
  } catch (error) {
    stopped(error);
  }

  const passed = results.filter((row) => row.pass).length;
  const payload = {
    results,
    crashes: state.crashes,
    unexpected: state.unexpected,
    diagnostics: `popout harness: ${passed}/${results.length} passed, resolveRepo=${state.resolveRepoCalls.length}, diffCalls=${state.diffCalls.length}, spawns=${state.spawnCalls.length}`,
  };
  if (resultEl) {
    resultEl.textContent = `${passed}/${results.length} passed\n${results
      .filter((r) => !r.pass)
      .map((r) => `FAIL: ${r.name}`)
      .join("\n")}`;
  }
  document.documentElement.dataset.gpResult = encodeURIComponent(JSON.stringify(payload));
  if (reportUrl.startsWith("/__gp_result/")) {
    await fetch(reportUrl, { method: "POST", body: document.documentElement.outerHTML });
  }
}
