<script lang="ts">
  /**
   * Mavi's presence outside its own view. Mounted once by App:
   * - starts the store after the first paint, so the header badge, the dock
   *   pill, the quit question and Explorer know about running threads before
   *   anyone opens Mavi;
   * - forwards the files a thread's agent changes to the terminal dock, so
   *   open file panes reload and Follow agent works for Mavi too;
   * - announces a thread that starts waiting for an answer, or fails, unless
   *   that thread is on screen in a focused window. Only transitions this run
   *   saw are announced (`maviNotices`), so a reload is quiet.
   */
  import { onMount, untrack } from "svelte";
  import { maviStore } from "../../mavi/store.svelte";
  import { childTabNotice, maviNotices, moveMaviAttendance } from "../../mavi/notify";
  import { childTabs } from "../../mavi/childTabs.svelte";
  import { showMaviThread } from "../../mavi/navigate";
  import type { ThreadStatus } from "../../mavi/threads";
  import { toastStore } from "../../stores/toastStore";
  import { repoStore } from "../../stores/repoStore";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { agentEvents } from "../../terminal/agentEvents";
  import { terminalAttendance } from "../../stores/sessionAlertsStore";

  let ready = $state(false);
  // The whole store publishes on every poll; a derived of the one field read
  // here compares by value, so the attendance effect below re-runs on a tab
  // switch, not on every status refresh.
  const maviTabActive = $derived($repoStore.activeTab === "mavi");
  const seen = new Map<string, ThreadStatus>();
  const announced = new Map<string, number>();

  onMount(() => {
    // After first paint: starting Mavi must never delay opening a repository.
    const start = () => {
      void maviStore
        .init()
        .catch(() => {})
        .finally(() => (ready = true));
    };
    if (typeof requestIdleCallback === "function") {
      const handle = requestIdleCallback(start, { timeout: 2000 });
      return () => cancelIdleCallback(handle);
    }
    const timer = setTimeout(start, 300);
    return () => clearTimeout(timer);
  });

  // Files a Mavi agent changes reach the dock the way a terminal agent's do:
  // open file panes showing them reload, and Follow agent can show them.
  onMount(() =>
    maviStore.onFileChanged((record, path) => {
      if (record.target.kind !== "local") return;
      agentEvents.dispatchTouchedFile({ id: `mavi:${record.key}`, repo_path: record.target.root, path, artifact: false });
    }),
  );

  // A terminal tab the agent started that needs the person, finished or ended:
  // a card in its thread (MaviChildTabs) and, off screen, a toast.
  onMount(() => {
    void childTabs.start().catch(() => {});
    return childTabs.onChange(({ threadKey, card, announce }) => {
      if (!announce || onScreen(threadKey)) return;
      const record = maviStore.record(threadKey);
      if (!record) return;
      toastStore.warning(childTabNotice(card, record.title), { label: "Open", onClick: () => void showMaviThread(threadKey) });
    });
  });

  function onScreen(key: string): boolean {
    return (
      typeof document !== "undefined" &&
      document.visibilityState === "visible" &&
      document.hasFocus() &&
      $interfaceStore.globalSurface === "repository" &&
      maviTabActive &&
      // False while an expanded terminal dock covers the view.
      maviStore.isShown(key)
    );
  }

  // The native notifier (`crate::alerts`) hears a thread under its agent
  // session id and stays quiet about the ones on screen: every thread a pane
  // shows, not only the focused one. Which threads those are only the page
  // knows; window focus the host reads itself. Reported through the one
  // attendance list terminals use, since the host keeps one.
  let attended: string[] = [];
  $effect(() => {
    const shown =
      $interfaceStore.globalSurface === "repository" && maviTabActive && maviStore.viewing;
    const ids = shown
      ? maviStore.panes.flatMap((pane) => {
          const sessionId = pane.key ? maviStore.record(pane.key)?.sessionId : undefined;
          return sessionId ? [sessionId] : [];
        })
      : [];
    untrack(() => {
      attended = moveMaviAttendance(terminalAttendance, attended, ids);
    });
  });
  onMount(() => () => {
    attended = moveMaviAttendance(terminalAttendance, attended, []);
  });

  $effect(() => {
    if (!ready) return;
    const now = maviStore.records.map((record) => [record.key, maviStore.status(record)] as const);
    untrack(() => {
      for (const notice of maviNotices(seen, now, announced)) {
        if (onScreen(notice.key)) continue;
        const record = maviStore.record(notice.key);
        if (!record) continue;
        const open = { label: "Open", onClick: () => void showMaviThread(notice.key) };
        if (notice.kind === "needs_you") toastStore.warning(`“${record.title}” is waiting for your answer.`, open);
        else toastStore.warning(`“${record.title}” stopped with an error.`, open);
      }
    });
  });
</script>
