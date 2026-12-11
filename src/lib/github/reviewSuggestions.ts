/**
 * Helpers for GitHub Markdown code suggestion blocks (` ```suggestion `)
 * inside inline PR review composers and rendered thread/draft cards.
 */

export type SuggestionBodyPart =
  | { kind: "text"; text: string }
  | { kind: "suggestion"; code: string };

/**
 * Strips leading diff prefix (`+ `, `- `, `  `, `+`, `-`) from a single
 * unified-diff snippet line and wraps it in a GitHub `suggestion` fence.
 */
export function formatSuggestionBlock(snippet: string): string {
  const raw = snippet.replace(/\r\n/g, "\n");
  const stripped = raw
    .split("\n")
    .map((line) => line.replace(/^[+-] ?|^  /, ""))
    .join("\n");
  return `\`\`\`suggestion\n${stripped}\n\`\`\``;
}

/**
 * Splits a review comment body into plain text and `suggestion` fenced blocks
 * so UI components can highlight suggested code changes distinctly.
 */
export function parseSuggestionBlocks(body: string): SuggestionBodyPart[] {
  if (!body) return [];
  const regex = /```suggestion[ \t]*\r?\n([\s\S]*?)```/g;
  const parts: SuggestionBodyPart[] = [];
  let cursor = 0;
  for (const match of body.matchAll(regex)) {
    const start = match.index ?? 0;
    if (start > cursor) {
      const text = body.slice(cursor, start).trim();
      if (text) parts.push({ kind: "text", text });
    }
    const code = (match[1] ?? "").replace(/\r?\n$/, "");
    parts.push({ kind: "suggestion", code });
    cursor = start + match[0].length;
  }
  if (cursor < body.length) {
    const tail = body.slice(cursor).trim();
    if (tail) parts.push({ kind: "text", text: tail });
  }
  if (parts.length === 0 && body.trim()) {
    parts.push({ kind: "text", text: body });
  }
  return parts;
}
