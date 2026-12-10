import { describe, expect, it, vi } from "vitest";
import {
  escapeHtml,
  renderStreamingMarkdownPreview,
  splitStreamingMarkdown,
} from "./streamingMarkdownPreview";
import { shouldUseStreamingPreview } from "./markdownSurface";

describe("splitStreamingMarkdown", () => {
  it("handles empty input", () => {
    expect(splitStreamingMarkdown("")).toEqual({
      settled: "",
      trailing: "",
      inOpenFence: false,
      openFenceLang: "",
      openFenceBody: "",
    });
  });

  it("keeps a single active line in trailing when no newline has arrived", () => {
    const result = splitStreamingMarkdown("Streaming first tokens");
    expect(result.settled).toBe("");
    expect(result.trailing).toBe("Streaming first tokens");
    expect(result.inOpenFence).toBe(false);
  });

  it("splits completed lines from the active trailing line", () => {
    const result = splitStreamingMarkdown("### Heading\n\n- item one\nPartial line");
    expect(result.settled).toBe("### Heading\n\n- item one\n");
    expect(result.trailing).toBe("Partial line");
    expect(result.inOpenFence).toBe(false);
  });

  it("treats newline-terminated content as settled", () => {
    const result = splitStreamingMarkdown("Completed paragraph\n");
    expect(result.settled).toBe("Completed paragraph\n");
    expect(result.trailing).toBe("");
  });

  it("detects an unclosed fenced code block and isolates it from settled blocks", () => {
    const result = splitStreamingMarkdown("Intro\n\n```ts\nconst a = 1;\nconst b = 2");
    expect(result.inOpenFence).toBe(true);
    expect(result.openFenceLang).toBe("ts");
    expect(result.settled).toBe("Intro\n");
    expect(result.openFenceBody).toBe("const a = 1;\nconst b = 2");
  });

  it("recognizes closed fences and resumes normal trailing-line splitting", () => {
    const result = splitStreamingMarkdown("```ts\nconst x = 1;\n```\nAfter fence");
    expect(result.inOpenFence).toBe(false);
    expect(result.settled).toBe("```ts\nconst x = 1;\n```\n");
    expect(result.trailing).toBe("After fence");
  });

  it("rejects unsafe language tags on fences", () => {
    const result = splitStreamingMarkdown('```ts" onclick="alert(1)\nconst x = 1;');
    expect(result.inOpenFence).toBe(true);
    expect(result.openFenceLang).toBe("");
  });

  it("ignores backtick fences whose info string contains backticks", () => {
    const result = splitStreamingMarkdown("```not`a`fence\nnext");
    expect(result.inOpenFence).toBe(false);
  });
});

describe("renderStreamingMarkdownPreview", () => {
  it("returns empty string for empty input", () => {
    expect(renderStreamingMarkdownPreview("")).toBe("");
  });

  it("renders headings, lists, blockquotes, horizontal rules, code blocks, and tables", () => {
    const md = [
      "### Streaming Sanitization",
      "",
      "- First `code` item with **bold**, __strong__, *italic*, ~~old~~, and [link](https://example.com)",
      "- Second item",
      "",
      "1. Step one",
      "2. Step two",
      "",
      "> Quoted note",
      "",
      "---",
      "",
      "| Surface | Renderer |",
      "| --- | --- |",
      "| PR | `MarkDev` |",
      "",
      "```ts",
      "export const ok = true;",
      "```",
      "",
      "Active trailing line with `inline`",
    ].join("\n");

    const html = renderStreamingMarkdownPreview(md);
    expect(html).toContain("<h3>Streaming Sanitization</h3>");
    expect(html).toContain("<ul><li>First <code>code</code> item with <strong>bold</strong>, <strong>strong</strong>, <em>italic</em>, <del>old</del>, and <a href=\"https://example.com\">link</a></li>");
    expect(html).toContain("<ol><li>Step one</li><li>Step two</li></ol>");
    expect(html).toContain("<blockquote><p>Quoted note</p></blockquote>");
    expect(html).toContain("<hr>");
    expect(html).toContain("<table><thead><tr><th>Surface</th><th>Renderer</th></tr></thead><tbody><tr><td>PR</td><td><code>MarkDev</code></td></tr></tbody></table>");
    expect(html).toContain('<pre><code class="language-ts">export const ok = true;</code></pre>');
    expect(html).toContain('<p>Active trailing line with <code>inline</code><span class="gp-md-stream-cursor" aria-hidden="true"></span></p>');
  });

  it("renders active trailing headings and list items with the streaming cursor", () => {
    expect(renderStreamingMarkdownPreview("## Heading in prog")).toContain(
      '<h2>Heading in prog<span class="gp-md-stream-cursor" aria-hidden="true"></span></h2>',
    );
    expect(renderStreamingMarkdownPreview("- bullet in prog")).toContain(
      '<ul><li>bullet in prog<span class="gp-md-stream-cursor" aria-hidden="true"></span></li></ul>',
    );
    expect(renderStreamingMarkdownPreview("1. ordered in prog")).toContain(
      '<ol><li>ordered in prog<span class="gp-md-stream-cursor" aria-hidden="true"></span></li></ol>',
    );
  });

  it("keeps unclosed inline tokens literal without flickering broken tags", () => {
    const html = renderStreamingMarkdownPreview("Waiting for `unclosed and **half bold");
    expect(html).not.toContain("<code>");
    expect(html).not.toContain("<strong>");
    expect(html).toContain("Waiting for `unclosed and **half bold");
  });

  it("renders open fenced code blocks safely while code tokens stream", () => {
    const html = renderStreamingMarkdownPreview("~~~rust\nlet x = \"<tag>\";");
    expect(html).toContain('<pre><code class="language-rust">let x = &quot;&lt;tag&gt;&quot;;</code></pre>');
  });

  it("handles paragraphs followed directly by a table and tables with empty body", () => {
    const html = renderStreamingMarkdownPreview("Intro line\n| A | B |\n| --- | --- |\n");
    expect(html).toContain("<p>Intro line</p>");
    expect(html).toContain("<table><thead><tr><th>A</th><th>B</th></tr></thead></table>");
  });

  it("escapes all raw and partial HTML tags to prevent XSS", () => {
    const hostile = [
      "<script>alert(1)</script>",
      '<img src=x onerror="alert(2)">',
      '<svg onload="alert(3)">',
      "Trailing partial <script",
    ].join("\n");

    const html = renderStreamingMarkdownPreview(hostile);
    expect(html).not.toContain("<script");
    expect(html).not.toContain("<img");
    expect(html).not.toContain("<svg");
    expect(html).not.toMatch(/<[a-z][^>]*\bon\w+=/i);
    expect(html).toContain("&lt;script&gt;alert(1)&lt;/script&gt;");
    expect(html).toContain("&lt;img src=x onerror=&quot;alert(2)&quot;&gt;");
    expect(html).toContain("&lt;svg onload=&quot;alert(3)&quot;&gt;");
    expect(html).toContain("Trailing partial &lt;script");
  });

  it("neutralizes disallowed URL schemes while allowing https, mailto, fragments, and relative paths", () => {
    const md = [
      "[js](javascript:alert(1))",
      "[data](data:text/html,<script>alert(1)</script>)",
      "[proto](//evil.example/x)",
      "[ctrl](https://example.com/\u0000bad)",
      "[ok](https://example.com/a?x=1&y=2)",
      "[mail](mailto:dev@example.com)",
      "[frag](#section-1)",
      "[rel](docs/guide.md)",
    ].join("\n");

    const html = renderStreamingMarkdownPreview(md);
    expect(html).toContain('<a href="#">js</a>');
    expect(html).toContain('<a href="#">data</a>');
    expect(html).toContain('<a href="#">proto</a>');
    expect(html).toContain('<a href="#">ctrl</a>');
    expect(html).toContain('<a href="https://example.com/a?x=1&amp;y=2">ok</a>');
    expect(html).toContain('<a href="mailto:dev@example.com">mail</a>');
    expect(html).toContain('<a href="#section-1">frag</a>');
    expect(html).toContain('<a href="docs/guide.md">rel</a>');
  });

  it("escapes all HTML metacharacters in escapeHtml", () => {
    expect(escapeHtml(`&<>"'`)).toBe("&amp;&lt;&gt;&quot;&#39;");
  });

  it("triggers zero canonical IPC renders during streaming frames and one on completion", async () => {
    const renderCanonical = vi.fn(async (md: string) => ({ html: `<p>${escapeHtml(md)}</p>` }));
    const frames = ["### ", "### Summary\n", "### Summary\n- one", "### Summary\n- one\n- two"];

    let lastPreview = "";
    for (const frame of frames) {
      if (shouldUseStreamingPreview("mavi-stream", true)) {
        lastPreview = renderStreamingMarkdownPreview(frame);
      } else {
        await renderCanonical(frame);
      }
    }
    expect(renderCanonical).not.toHaveBeenCalled();
    expect(lastPreview).toContain("<h3>Summary</h3>");

    // Handoff on completion: streaming becomes false -> canonical render runs once.
    const finalText = frames[frames.length - 1];
    expect(shouldUseStreamingPreview("mavi-message", false)).toBe(false);
    await renderCanonical(finalText);
    expect(renderCanonical).toHaveBeenCalledTimes(1);
    expect(renderCanonical).toHaveBeenCalledWith(finalText);
  });
});
