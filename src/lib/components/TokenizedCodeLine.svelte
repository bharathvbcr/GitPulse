<script lang="ts">
  import {
    detectLanguageFromPath,
    tokenClass,
    tokenizeLine,
    type SupportedLanguage,
    type SyntaxToken,
  } from "../files/syntaxHighlight";
  import { extractIdentifierAt, pickIdentifierOnLine } from "../codeintel/inlineNavigation";
  import type { DiffSpan } from "../diff/highlight";

  interface Props {
    /** Pre-composed diff spans (DiffViewer) or omit and pass `text` + `language`/`filePath`. */
    spans?: readonly DiffSpan[];
    /** Plain code text of the line (without diff +/- marker), used for exact column-offset extraction. */
    lineText: string;
    /** Optional language when `spans` is not provided. */
    language?: SupportedLanguage;
    /** Optional file path to infer language when `spans` and `language` are omitted. */
    filePath?: string;
    /** Whether syntax coloring is active (defaults to true). */
    syntaxActive?: boolean;
    /** Diff line kind for intra-line change tinting. */
    lineKind?: "add" | "del" | "ctx" | "meta" | "hdr" | "binary";
    /** Whether this line holds the active search match. */
    isActiveMatch?: boolean;
    /** Whether line text wraps. */
    wrapping?: boolean;
    /** Optional additional classes for the outer container span. */
    class?: string;
    /** Called on Cmd/Ctrl+Click of an identifier token with the exact extracted symbol name. */
    onSymbolClick?: (symbolName: string, event: MouseEvent) => void;
    /** Called when hovering an identifier token with the extracted symbol name and anchor element. */
    onSymbolHover?: (symbolName: string, anchorEl: HTMLElement) => void;
    /** Called when the pointer leaves an identifier token. */
    onSymbolLeave?: () => void;
  }

  let {
    spans,
    lineText,
    language,
    filePath = "",
    syntaxActive = true,
    lineKind = "ctx",
    isActiveMatch = false,
    wrapping = false,
    class: className = "",
    onSymbolClick,
    onSymbolHover,
    onSymbolLeave,
  }: Props = $props();

  const resolvedLanguage = $derived<SupportedLanguage>(
    language ?? detectLanguageFromPath(filePath),
  );

  const effectiveSpans = $derived.by<readonly DiffSpan[]>(() => {
    if (spans) return spans;
    if (!lineText) return [];
    const tokens: SyntaxToken[] = syntaxActive
      ? tokenizeLine(lineText, resolvedLanguage)
      : [{ text: lineText, type: "text" }];
    return tokens.map((tok) => ({
      text: tok.text,
      token: tok.type,
      changed: false,
      match: false,
    }));
  });

  const indexedSpans = $derived.by(() => {
    let offset = 0;
    return effectiveSpans.map((span, idx) => {
      const startOffset = offset;
      offset += span.text.length;
      return { span, idx, startOffset };
    });
  });

  function isInteractiveToken(token: SyntaxToken["type"]): boolean {
    return (
      token === "variable" ||
      token === "property" ||
      token === "type" ||
      token === "function"
    );
  }

  function resolveSymbolAt(spanText: string, startOffset: number): string | null {
    const direct = extractIdentifierAt(lineText, startOffset + 1);
    if (direct) return direct.name;
    return pickIdentifierOnLine(spanText, 1);
  }

  function handleClick(event: MouseEvent, spanText: string, startOffset: number): void {
    if (!onSymbolClick) return;
    if (!(event.metaKey || event.ctrlKey) || event.altKey) return;
    const symbolName = resolveSymbolAt(spanText, startOffset);
    if (!symbolName) return;
    event.preventDefault();
    event.stopPropagation();
    onSymbolClick(symbolName, event);
  }

  function handlePointerEnter(
    event: PointerEvent,
    token: SyntaxToken["type"],
    spanText: string,
    startOffset: number,
  ): void {
    if (!onSymbolHover || !isInteractiveToken(token)) return;
    const symbolName = resolveSymbolAt(spanText, startOffset);
    if (!symbolName) return;
    const el = event.currentTarget;
    if (el instanceof HTMLElement) {
      onSymbolHover(symbolName, el);
    }
  }

  function handlePointerLeave(token: SyntaxToken["type"]): void {
    if (!onSymbolLeave || !isInteractiveToken(token)) return;
    onSymbolLeave();
  }

  const interactive = $derived(Boolean(onSymbolClick || onSymbolHover));
</script>

<span
  class="{className} {wrapping ? 'whitespace-pre-wrap wrap-break-word' : 'whitespace-pre'}"
  >{#each indexedSpans as { span, idx, startOffset } (idx)}<!-- Justified: Cmd/Ctrl+click and pointer hover inspect symbol definitions without adding thousands of tab stops. --><!-- svelte-ignore a11y_no_static_element_interactions --><!-- svelte-ignore a11y_click_events_have_key_events --><span
      class="{syntaxActive ? tokenClass(span.token) : ''} {span.changed
        ? lineKind === 'del'
          ? 'rounded-sm bg-danger/35 font-semibold'
          : 'rounded-sm bg-ok/35 font-semibold'
        : ''} {span.match
        ? isActiveMatch
          ? 'rounded-sm bg-warn text-onWarn'
          : 'rounded-sm bg-warn/30'
        : ''} {interactive && isInteractiveToken(span.token)
        ? 'hover:underline decoration-accent/60 cursor-pointer'
        : ''}"
      data-token-type={span.token}
      data-token-offset={startOffset}
      onclick={(e) => handleClick(e, span.text, startOffset)}
      onpointerenter={(e) => handlePointerEnter(e, span.token, span.text, startOffset)}
      onpointerleave={() => handlePointerLeave(span.token)}>{span.text}</span
    >{/each}</span
>
