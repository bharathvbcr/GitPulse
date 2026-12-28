<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Persistent app-wide screen reader live regions (polite + assertive).
   *
   * Both containers remain mounted from first paint so VoiceOver, NVDA, JAWS,
   * and Orca watch them before messages arrive. Alternating a trailing zero-width
   * space on repeated identical text ensures consecutive identical announcements
   * trigger a DOM text mutation and are spoken again.
   */
  import { announcerStore, type AnnouncementEntry } from "../ui/announcer";

  function renderText(entry: AnnouncementEntry): string {
    if (!entry.message) return "";
    return entry.seq % 2 === 0 ? `${entry.message}\u200B` : entry.message;
  }

  const politeText = $derived(renderText($announcerStore.polite));
  const assertiveText = $derived(renderText($announcerStore.assertive));
</script>

<div
  class="sr-only"
  role="status"
  aria-live="polite"
  aria-atomic="true"
  data-testid="sr-announcer-polite"
  data-seq={$announcerStore.polite.seq}
>
  {politeText}
</div>
<div
  class="sr-only"
  role="alert"
  aria-live="assertive"
  aria-atomic="true"
  data-testid="sr-announcer-assertive"
  data-seq={$announcerStore.assertive.seq}
>
  {assertiveText}
</div>
