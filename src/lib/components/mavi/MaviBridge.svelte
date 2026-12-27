<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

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
  import { childTabNotice, maviNotices, moveMaviAttendance } from "../../mavi/notify";
  import { childTabs } from "../../mavi/childTabs.svelte";
  import { showMaviThread } from "../../mavi/navigate";
  import type { ThreadRecord, ThreadStatus } from "../../mavi/threads";
  import { toastStore } from "../../stores/toastStore";
  import { repoStore } from "../../stores/repoStore";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { sessionAlerts } from "../../stores/sessionAlertsStore";
  import {
    notificationRoutingStore,
    routeNotification,
    type NotificationSeverity,
  } from "../../notifications/routing";
  import { bootCoordinator } from "../../boot/bootCoordinator";
  import { agentEvents } from "../../terminal/agentEvents";
  import { terminalAttendance } from "../../stores/sessionAlertsStore";
  import { deferUntilMainReadyIdle } from "../../boot/postReady";

  let ready = $state(false);
  // The whole store publishes on every poll; a derived of the one field read
  // here compares by value, so the attendance effect below re-runs on a tab
  // switch, not on every status refresh.
  const maviTabActive = $derived($repoStore.activeTab === "mavi");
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
    let disposed = false;
    const cancel = deferUntilMainReadyIdle(() => {
      if (disposed) return;
      void bootCoordinator
        .ensureNotificationConfig()
        .then(({ mutedRepositoryIds }) => {
          if (!disposed) profileMutedRepos = mutedRepositoryIds;
        })
        .catch(() => {});
      // After cmd_main_ready + idle: initialize metadata only, deferring pane
      // timeline replay until the user opens Mavi.
      void maviStore
        .initMetadata()
        .catch(() => {})
        .finally(() => {
          if (!disposed) ready = true;
        });
    });
    return () => {
      disposed = true;
      cancel();
    };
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
    const cancelStart = deferUntilMainReadyIdle(() => {
      void childTabs.start().catch(() => {});
    });
    const stopOnChange = childTabs.onChange(({ threadKey, card, announce }) => {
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
    return () => {
      cancelStart();
      stopOnChange();
    };
  });

  // Compared by value: interfaceStore publishes a fresh object per preference
  // write, and a bare read in the attendance effect below re-ran it on each.
  const globalSurface = $derived($interfaceStore.globalSurface);

  function onScreen(key: string): boolean {
    return (
      typeof document !== "undefined" &&
      document.visibilityState === "visible" &&
      document.hasFocus() &&
      globalSurface === "repository" &&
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
      globalSurface === "repository" && maviTabActive && maviStore.viewing;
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
    // The thread's own status: a waiting terminal tab has its own toast above.
    // A delegation that failed before it had a thread is announced for its
    // parent, where its reason is shown. A completed one interrupts nobody:
    // its result goes to the parent's agent.
    const orphans = maviStore.delegationsWithoutThread();
    const now = [
      ...maviStore.records.map((record) => [record.key, maviStore.ownStatus(record)] as const),
      ...orphans.map((d) => [`delegation:${d.id}`, d.status === "failed" ? "failed" : "working"] as const),
    ];
    untrack(() => {
      for (const notice of maviNotices(seen, now, announced)) {
        const orphan = orphans.find((d) => `delegation:${d.id}` === notice.key);
        const key = orphan?.parent_key ?? notice.key;
        if (onScreen(key)) continue;
        const record = maviStore.record(key);
        if (!record) continue;
        const severity: NotificationSeverity = notice.kind === "needs_you" ? "blocking" : "error";
        if (!allowNotification(record, severity)) continue;
        const open = { label: "Open", onClick: () => void showMaviThread(key) };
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
            message: orphan
              ? `“${orphan.title}”, delegated by “${record.title}”, couldn't start.`
              : `“${record.title}” stopped with an error.`,
            action: open,
          });
        }
      }
    });
  });
</script>
