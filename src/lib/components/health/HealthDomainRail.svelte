<script lang="ts">
  import { healthSectionsByDomain, HEALTH_NAV_SECTIONS } from "../../health/sections";
  import { formatSectionCount, isBounded, type SectionCount } from "../../health/counts";
  import { toneLabel } from "../../health/format";
  import type { HealthTone } from "../../health/summary";
  import { roleTone } from "./tone";

  export interface HealthRailItemStatus {
    tone: HealthTone;
    /** Short status text for the rail badge (e.g. "1 high", "none", "not checked"). */
    value: string;
    /** Optional SectionCount; when bounded, its shortfall is disclosed on the title/badge. */
    count?: SectionCount | null;
    /** Optional tooltip describing why this section has its tone. */
    title?: string;
  }

  let {
    activeSection,
    statuses,
    onselect,
  }: {
    activeSection: string;
    statuses: ReadonlyMap<string, HealthRailItemStatus>;
    onselect: (sectionId: string) => void;
  } = $props();

  const domainGroups = healthSectionsByDomain();
  const navOrder = HEALTH_NAV_SECTIONS.map((s) => s.id);

  let railEl: HTMLElement | undefined = $state();

  function statusFor(id: string): HealthRailItemStatus {
    return statuses.get(id) ?? { tone: "unknown", value: "—" };
  }

  function badgeTitle(label: string, item: HealthRailItemStatus): string {
    if (item.title) return item.title;
    if (item.count && isBounded(item.count)) {
      return `${label}: ${formatSectionCount(item.count)}`;
    }
    return `${label}: ${item.value}`;
  }

  function handleKeydown(event: KeyboardEvent, currentId: string) {
    const index = navOrder.indexOf(currentId);
    if (index === -1) return;

    let nextIndex: number | null = null;
    if (event.key === "ArrowDown") {
      nextIndex = (index + 1) % navOrder.length;
    } else if (event.key === "ArrowUp") {
      nextIndex = (index - 1 + navOrder.length) % navOrder.length;
    } else if (event.key === "Home") {
      nextIndex = 0;
    } else if (event.key === "End") {
      nextIndex = navOrder.length - 1;
    } else if (event.key === "Enter") {
      event.preventDefault();
      onselect(currentId);
      return;
    } else {
      return;
    }

    event.preventDefault();
    const targetId = navOrder[nextIndex];
    const nextButton = railEl?.querySelector<HTMLButtonElement>(
      `[data-health-nav-item="${CSS.escape(targetId)}"]`,
    );
    nextButton?.focus();
  }

  const activeStatus = $derived(statusFor(activeSection));
</script>

<!-- Narrow pane (< @2xl): single-row grouped selector above the detail pane so
     HealthTable retains full pane width without clipping. -->
<div
  class="flex items-center gap-2 @2xl:hidden shrink-0"
  data-health-narrow-selector
>
  <label for="health-section-select" class="gp-label shrink-0">Section</label>
  <select
    id="health-section-select"
    aria-label="Health section"
    class="gp-select flex-1 min-w-0"
    value={activeSection}
    onchange={(e) => onselect(e.currentTarget.value)}
  >
    {#each domainGroups as group (group.domain.id)}
      <optgroup label={group.domain.label}>
        {#each group.sections as section (section.id)}
          {@const item = statusFor(section.id)}
          <option value={section.id}>{section.label} — {item.value}</option>
        {/each}
      </optgroup>
    {/each}
  </select>
  <span
    class="gp-chip shrink-0"
    data-kind="label"
    data-tone={roleTone(activeStatus.tone)}
    title={activeStatus.title ?? activeStatus.value}
  >
    {activeStatus.value}
  </span>
</div>

<!-- Desktop split pane (>= @2xl): fixed-width domain & section status rail.
     Compact vertical rhythm so all 4 domain groups and all 11 sections fit
     above the 800px fold with zero scrolling. -->
<nav
  bind:this={railEl}
  aria-label="Health sections"
  data-health-rail
  class="hidden @2xl:flex flex-col gap-2 min-h-0 overflow-y-auto pr-1"
>
  {#each domainGroups as group (group.domain.id)}
    <div class="space-y-0.5" data-health-domain={group.domain.id}>
      <div class="gp-label px-2 pt-0.5 pb-0.5 text-textMuted">
        {group.domain.label}
      </div>
      <ul class="space-y-0.5">
        {#each group.sections as section (section.id)}
          {@const item = statusFor(section.id)}
          {@const isActive = activeSection === section.id}
          <li>
            <button
              type="button"
              data-health-nav-item={section.id}
              data-selected={isActive ? "true" : undefined}
              aria-current={isActive ? "page" : undefined}
              title={badgeTitle(section.label, item)}
              onclick={() => onselect(section.id)}
              onkeydown={(e) => handleKeydown(e, section.id)}
              class="gp-row w-full justify-between text-left cursor-pointer focus-visible:outline-2 focus-visible:outline-accent {isActive ? 'font-medium' : 'text-textSecondary hover:text-textPrimary'}"
            >
              <span class="truncate min-w-0 text-xs">{section.label}</span>
              <span
                class="gp-chip shrink-0"
                data-kind="label"
                data-tone={roleTone(item.tone)}
              >
                {item.value}
                <span class="sr-only">— {toneLabel(item.tone)}</span>
              </span>
            </button>
          </li>
        {/each}
      </ul>
    </div>
  {/each}
</nav>
