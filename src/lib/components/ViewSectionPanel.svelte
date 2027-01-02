<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import type { ViewTab } from "../repos/persist";
  import { panelId, tabId } from "../dom/tablist";
  import { repoStore } from "../stores/repoStore";

  /**
   * The panel half of a view's section tablist.
   *
   * The section switcher (now `ViewSectionTabs`, in the header) once declared
   * `role="tab"` and `aria-controls` pointing at nothing, because no element
   * in the app carried `role="tabpanel"`. A tab
   * that controls a panel which does not exist is an announcement without a
   * referent: assistive technology reports the relationship and then cannot
   * follow it. This is the referent.
   *
   * It is also the one place the per-repository leaves are keyed. The shell
   * around them (Sidebar, the section bar, the status bar, this panel element)
   * survives a repository tab switch; what is inside a panel is a file tree,
   * a diff, a commit table, a measurement, each with scroll offsets, open
   * tabs, drafts and in-flight requests that belong to one repository. Keying
   * the content by `currentPath` is what stops those leaking into the next
   * repository. Untangling a leaf so it can survive a switch too is a
   * per-leaf decision; until it is made, the leaf is rebuilt.
   *
   * It has no `tabindex`. A click gives focus to the nearest focusable
   * ancestor, and the arrows, Page Down and End scroll from whatever holds
   * focus: a focusable panel takes both from the diff or file inside it, and
   * the panel itself never scrolls. Left alone, the browser scrolls what was
   * clicked, and a viewer's own keys see that nothing else holds focus.
   */
  let {
    view,
    section,
    children,
    class: className = "",
  }: {
    view: ViewTab;
    /**
     * The active section id. Null while a view is resolving its default,
     * which is a real state and not an error — the panel still exists, it
     * just has no tab to point back at yet.
     */
    section: string | null;
    children: import("svelte").Snippet;
    class?: string;
  } = $props();
</script>

<div
  role="tabpanel"
  id={section ? panelId(view, section) : undefined}
  aria-labelledby={section ? tabId(view, section) : undefined}
  class="flex-1 flex flex-col min-h-0 {className}"
>
  {#key $repoStore.currentPath}
    {@render children()}
  {/key}
</div>
