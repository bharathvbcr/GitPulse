<script lang="ts">
  import {
    endRequestOutcome,
    hostRelief,
    hostReliefActionStore,
    reliefStatusKey,
    requestEndTree,
    requestPauseTree,
    triggerReliefTreeAction,
    triggerResumeAll,
  } from "../../health/hostRelief";
  import HostReliefPanel from "./HostReliefPanel.svelte";

  /**
   * The Health row for the memory-pressure supervisor: reads the published
   * status (kept fresh while this is on screen) and sends the "Resume all"
   * request through the shared action helper. What it shows is `HostReliefPanel`.
   */
  const requesting = $derived($hostReliefActionStore.requesting);
  const requestedAgainst = $derived($hostReliefActionStore.requestedAgainst);
  const requested = $derived(requestedAgainst !== null && requestedAgainst === reliefStatusKey($hostRelief));
  const error = $derived($hostReliefActionStore.error);
  const note = $derived($hostReliefActionStore.note);
  const endRequest = $derived($hostReliefActionStore.endRequest);

  // Ages are read from the clock each time the status is read, which is as
  // often as the poll that keeps it fresh.
  const now = $derived.by(() => {
    void $hostRelief;
    return Date.now();
  });

  // The End request being followed: what it says is read from the published
  // status, so "requested" is never shown as "ended" and a refusal is shown.
  const endNote = $derived.by(() => {
    if (!endRequest) return "";
    const current = $hostRelief;
    const status = current && (current.state === "fresh" || current.state === "stale") ? current.status : null;
    const result = status ? endRequestOutcome(status, endRequest.tree, endRequest.at) : { state: "waiting" as const };
    switch (result.state) {
      case "ended":
        return "Ended: every process of it is gone.";
      case "ending":
        return "Asked to end. Waiting for it to exit; anything still running after 10 seconds is killed.";
      case "refused":
        return `Not ended. ${result.detail}`;
      default:
        return "End requested. Waiting for the supervisor's next check.";
    }
  });
</script>

<HostReliefPanel
  outcome={$hostRelief}
  {now}
  {requesting}
  {requested}
  {error}
  note={endNote || note}
  onresume={() => void triggerResumeAll($hostRelief)}
  onend={(tree) => void triggerReliefTreeAction(tree, requestEndTree, null)}
  onpause={(tree) => void triggerReliefTreeAction(tree, requestPauseTree, "Pause requested. The supervisor pauses it on its next check, if it still qualifies.")}
/>
