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
  import { get } from "svelte/store";
  import { maviStore } from "../../mavi/store.svelte";
  import { childTabNotice, maviNotices } from "../../mavi/notify";
  import { childTabs } from "../../mavi/childTabs.svelte";
  import { showMaviThread } from "../../mavi/navigate";
  import type { ThreadRecord, ThreadStatus } from "../../mavi/threads";
  import { toastStore } from "../../stores/toastStore";
  import { repoStore } from "../../stores/repoStore";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { sessionAlerts, loadSessionAlerts } from "../../stores/sessionAlertsStore";
  import {
    notificationRoutingStore,
    routeNotification,
    type NotificationSeverity,
  } from "../../notifications/routing";
  import { getNotificationSettings } from "../../workbench/client";
  import { agentEvents } from "../../terminal/agentEvents";

  let ready = $state(false);
  const seen = new Map<string, ThreadStatus>();
  const announced = new Map<string, number>();
  let profileMutedRepos = $state<string[]>([]);

  function recordRepoPath(record: ThreadRecord): string | null {
    return record.target.kind === "local" ? record.target.root : record.target.dir;
  }

  function allowNotification(record: ThreadRecord, severity: NotificationSeverity): boolean {
    const alerts = get(sessionAlerts).settings;
    const prefs = get(notificationRoutingStore);
    return routeNotification({
      severity,
      repoPath: recordRepoPath(record),
      laneId: record.key,
      enabled: alerts.enabled,
      quietStart: alerts.quiet_start,
      quietEnd: alerts.quiet_end,
      prefs,
      profileMutedRepos,
    }).deliver;
  }

  onMount(() => {
    void loadSessionAlerts().catch(() => {});
    void getNotificationSettings()
      .then((settings) => {
        profileMutedRepos = settings.muted_repository_ids;
      })
      .catch(() => {});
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
      const severity: NotificationSeverity =
        card.state === "needs_input" ? "blocking" : card.state === "done" ? "complete" : "error";
      if (!allowNotification(record, severity)) return;
      const open = { label: "Open", onClick: () => void showMaviThread(threadKey) };
      if (severity === "complete") {
        toastStore.add({ kind: "info", severity, message: childTabNotice(card, record.title), action: open });
      } else if (severity === "error") {
        toastStore.add({ kind: "error", severity, message: childTabNotice(card, record.title), action: open });
      } else {
        toastStore.add({ kind: "warning", severity, message: childTabNotice(card, record.title), action: open });
      }
    });
  });

  function onScreen(key: string): boolean {
    return (
      typeof document !== "undefined" &&
      document.visibilityState === "visible" &&
      document.hasFocus() &&
      $interfaceStore.globalSurface === "repository" &&
      $repoStore.activeTab === "mavi" &&
      // False while an expanded terminal dock covers the view.
      maviStore.viewing &&
      maviStore.openKey === key
    );
  }

  $effect(() => {
    if (!ready) return;
    const now = maviStore.records.map((record) => [record.key, maviStore.status(record)] as const);
    untrack(() => {
      for (const notice of maviNotices(seen, now, announced)) {
        if (onScreen(notice.key)) continue;
        const record = maviStore.record(notice.key);
        if (!record) continue;
        const severity: NotificationSeverity = notice.kind === "needs_you" ? "blocking" : "error";
        if (!allowNotification(record, severity)) continue;
        const open = { label: "Open", onClick: () => void showMaviThread(notice.key) };
        if (notice.kind === "needs_you") {
          toastStore.add({
            kind: "warning",
            severity: "blocking",
            message: `“${record.title}” is waiting for your answer.`,
            action: open,
          });
        } else {
          toastStore.add({
            kind: "error",
            severity: "error",
            message: `“${record.title}” stopped with an error.`,
            action: open,
          });
        }
      }
    });
  });
</script>
