<button type="button" class="gp-btn" aria-label="Turns — agent checkpoints"><span>Turns</span></button>
<button type="button" class="gp-btn" aria-label="Copy logs as raw text">Copy logs</button>
<button type="button" class="gp-btn" aria-label="Commit history"><span>History</span></button>
<button type="button" class="gp-btn" aria-label="Merge branches">Merge…</button>
<button type="button" class="gp-btn" aria-label="Previous missed block">↑ Prev</button>
<button type="button" class="gp-icon-btn" aria-label="Close task details">✕</button>
<button type="button" class="gp-icon-btn" aria-label="Match case">Aa</button>
<button type="button" class="gp-icon-btn relative" aria-label={badgedIconLabel("Open Diagnostics", count, "error")}>
  <span class="gp-attention-badge" aria-hidden="true">{count}</span>
</button>
<button type="button" class="gp-icon-btn relative" aria-label="Archive">
  <b class="gp-attention-badge" aria-hidden="true">4</b>
</button>
<button type="button" aria-label="Reset terminal text size">{fontSize}px</button>
<button type="button" class={iconOnly ? "gp-icon-btn" : "gp-btn"} aria-label={iconOnly ? "Ask agent" : undefined}>
  {#if !iconOnly}<span>Ask agent</span>{/if}
</button>
