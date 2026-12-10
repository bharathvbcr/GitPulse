import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { renderClientMarkdown, sanitizeMarkdownHtml } from "./clientMarkdown";

function normalizeHtml(html: string): string {
  return html
    .replace(/\r\n?/g, "\n")
    .replace(/\s*\/>/g, "/>")
    .replace(/>\s+</g, "><")
    .trim();
}

describe("clientMarkdown — GFM rendering", () => {
  it("renders headings with deduplicated slugs and anchor links", () => {
    const html = renderClientMarkdown("# Title\n\n## Sub *section*\n\n## Sub section");
    expect(html).toContain(
      '<h1 id="title">Title<a class="anchor" href="#title" aria-label="Link to this section">#</a></h1>',
    );
    expect(html).toContain(
      '<h2 id="sub-section">Sub <em>section</em><a class="anchor" href="#sub-section" aria-label="Link to this section">#</a></h2>',
    );
    expect(html).toContain(
      '<h2 id="sub-section-1">Sub section<a class="anchor" href="#sub-section-1" aria-label="Link to this section">#</a></h2>',
    );
  });

  it("renders nested lists, ordered start numbers, and GFM checklists", () => {
    const md = [
      "- one",
      "- two",
      "  - nested **two.a**",
      "  - nested two.b",
      "    1. deep ordered",
      "    2. deep ordered two",
      "- three",
      "",
      "3. third",
      "4. fourth",
      "",
      "- [ ] task open",
      "- [x] task done",
    ].join("\n");
    const html = renderClientMarkdown(md);
    expect(html).toContain("<ul>\n<li>one</li>");
    expect(html).toContain("<li>nested <strong>two.a</strong></li>");
    expect(html).toContain("<ol>\n<li>deep ordered</li>\n<li>deep ordered two</li>\n</ol>");
    expect(html).toContain('<ol start="3">\n<li>third</li>\n<li>fourth</li>\n</ol>');
    expect(html).toContain('<li><input disabled="" type="checkbox"/>\ntask open</li>');
    expect(html).toContain('<li><input disabled="" type="checkbox" checked=""/>\ntask done</li>');
  });

  it("renders GFM tables with column alignments and inline formatting", () => {
    const md = [
      "| Left | Center | Right |",
      "|:-----|:------:|------:|",
      "| a | **b** | `c` |",
      "| long cell with a [link](https://example.com) | x | 1.0 |",
    ].join("\n");
    const html = renderClientMarkdown(md);
    expect(html).toContain(
      '<table><thead><tr><th style="text-align: left">Left</th><th style="text-align: center">Center</th><th style="text-align: right">Right</th></tr></thead>',
    );
    expect(html).toContain(
      '<tr><td style="text-align: left">a</td><td style="text-align: center"><strong>b</strong></td><td style="text-align: right"><code>c</code></td></tr>',
    );
    expect(html).toContain('<a href="https://example.com">link</a>');
  });

  it("renders fenced and indented code blocks with escaped contents", () => {
    const md = [
      "```rust",
      'fn main() {',
      '    println!("hello <world> & \\"friends\\"");',
      "}",
      "```",
      "",
      "    indented code block",
      "",
      "```",
      "no language",
      "```",
    ].join("\n");
    const html = renderClientMarkdown(md);
    expect(html).toContain(
      '<pre><code class="language-rust">fn main() {\n    println!(&quot;hello &lt;world&gt; &amp; \\&quot;friends\\&quot;&quot;);\n}\n</code></pre>',
    );
    expect(html).toContain("<pre><code>indented code block\n</code></pre>");
    expect(html).toContain("<pre><code>no language\n</code></pre>");
  });

  it("renders blockquotes, callouts, links, autolinks, and images safely", () => {
    const md = [
      "> [!WARNING] Custom title",
      "> A warning with **bold** and `code`.",
      "",
      "See [docs](https://example.com/path?a=1&b=2) and <https://example.org>.",
      "",
      "![Badge](https://img.shields.io/badge/build-passing-green.svg)",
      "![Local](images/missing.png)",
    ].join("\n");
    const html = renderClientMarkdown(md);
    expect(html).toContain('class="callout" data-callout="warning" data-callout-type="warning"');
    expect(html).toContain('<span class="callout-title-inner">Custom title</span>');
    expect(html).toContain('<a href="https://example.com/path?a=1&amp;b=2">docs</a>');
    expect(html).toContain('<a href="https://example.org">https://example.org</a>');
    expect(html).toContain(
      '<img src="#" data-withheld-src="https://img.shields.io/badge/build-passing-green.svg" alt="Badge" loading="lazy"/>',
    );
    expect(html).toContain('<img src="images/missing.png" alt="Local" loading="lazy"/>');
  });
});

describe("clientMarkdown — streaming auto-close", () => {
  it("gracefully closes unclosed fenced code blocks while streaming", () => {
    const partial = "Here is a fix:\n\n```ts\nconst answer = 42;\nconsole.log(answer";
    const html = renderClientMarkdown(partial, { streaming: true });
    expect(html).toContain("<p>Here is a fix:</p>");
    expect(html).toContain('<pre><code class="language-ts">const answer = 42;\nconsole.log(answer\n</code></pre>');
    expect(html).not.toContain("```");
  });

  it("gracefully closes unclosed inline code and bold spans while streaming", () => {
    const codeTail = renderClientMarkdown("Call `renderClientMarkdown", { streaming: true });
    expect(codeTail).toContain("<code>renderClientMarkdown</code>");
    expect(codeTail).not.toContain("`");

    const boldTail = renderClientMarkdown("Status: **in progress", { streaming: true });
    expect(boldTail).toContain("<strong>in progress</strong>");
    expect(boldTail).not.toContain("**");
  });

  it("handles incomplete trailing links without leaking broken markup", () => {
    const html = renderClientMarkdown("Read [the guide](https://example.com/do", { streaming: true });
    expect(html).toContain("Read the guide");
    expect(html).not.toContain("<a ");
  });
});

describe("clientMarkdown — sanitizer allowlist hardening", () => {
  it("escapes raw HTML in markdown as text and strips dangerous tags/attributes in sanitizeMarkdownHtml", () => {
    const mdHtml = renderClientMarkdown('<div onclick="alert(1)">raw</div> [bad](javascript:alert(1))');
    expect(mdHtml).toContain('&lt;div onclick=&quot;alert(1)&quot;&gt;raw&lt;/div&gt;');
    expect(mdHtml).toContain('<a href="#">bad</a>');
    expect(mdHtml).not.toContain("javascript:");

    const dirty =
      '<p onclick="evil()">hi</p><script>alert(1)</script><iframe src="https://evil.test"></iframe>' +
      '<a href="&#106;avascript:alert(1)" onmouseover="x()">click</a>' +
      '<img src="javascript:alert(1)" onerror="boom()" alt="x"/>';
    const clean = sanitizeMarkdownHtml(dirty);
    expect(clean).not.toContain("script");
    expect(clean).not.toContain("iframe");
    expect(clean).not.toContain("onclick");
    expect(clean).not.toContain("onmouseover");
    expect(clean).not.toContain("onerror");
    expect(clean).not.toContain("javascript:");
    expect(clean).toContain("<p>hi</p>");
    expect(clean).toContain('<a href="#">click</a>');
  });

  it("stays linear on adversarial repeated brackets and emphasis markers", () => {
    const hostile = "[".repeat(40_000) + "\n\n" + "*a_".repeat(10_000);
    const start = performance.now();
    const html = renderClientMarkdown(hostile);
    const elapsed = performance.now() - start;
    expect(html.length).toBeGreaterThan(0);
    expect(elapsed).toBeLessThan(1000);
  });
});

describe("clientMarkdown — parity with Rust cmd_markdown_render fixture", () => {
  const fixturePath = fileURLToPath(new URL("../../../harness/markdownRender.fixture.json", import.meta.url));
  const rustFixture = JSON.parse(readFileSync(fixturePath, "utf8")) as { html: string };

  it("matches Rust cmd_markdown_render structure for headings, lists, checklists, links, tables, and code fences", () => {
    const heading = renderClientMarkdown("# GitPulse *Markdown* `viewer`");
    expect(rustFixture.html).toContain(
      '<h1 id="gitpulse-markdown-viewer">GitPulse <em>Markdown</em> <code>viewer</code><a class="anchor" href="#gitpulse-markdown-viewer" aria-label="Link to this section">#</a></h1>',
    );
    expect(normalizeHtml(heading)).toBe(
      normalizeHtml(
        '<h1 id="gitpulse-markdown-viewer">GitPulse <em>Markdown</em> <code>viewer</code><a class="anchor" href="#gitpulse-markdown-viewer" aria-label="Link to this section">#</a></h1>',
      ),
    );

    const checklist = renderClientMarkdown("- [ ] task open\n- [x] task done");
    const rustChecklist =
      '<ul>\n<li><input disabled="" type="checkbox"/>\ntask open</li>\n<li><input disabled="" type="checkbox" checked=""/>\ntask done</li>\n</ul>';
    expect(rustFixture.html).toContain(rustChecklist);
    expect(normalizeHtml(checklist)).toBe(normalizeHtml(rustChecklist));

    const table = renderClientMarkdown(
      [
        "| Left | Center | Right |",
        "|:-----|:------:|------:|",
        "| a | **b** | `c` |",
        "| long cell with a [link](https://example.com) | x | 1.0 |",
      ].join("\n"),
    );
    const rustTable =
      '<table><thead><tr><th style="text-align: left">Left</th><th style="text-align: center">Center</th><th style="text-align: right">Right</th></tr></thead><tbody>\n' +
      '<tr><td style="text-align: left">a</td><td style="text-align: center"><strong>b</strong></td><td style="text-align: right"><code>c</code></td></tr>\n' +
      '<tr><td style="text-align: left">long cell with a <a href="https://example.com">link</a></td><td style="text-align: center">x</td><td style="text-align: right">1.0</td></tr>\n' +
      "</tbody></table>";
    expect(rustFixture.html).toContain(rustTable);
    expect(normalizeHtml(table)).toBe(normalizeHtml(rustTable));

    const nestedList = renderClientMarkdown(
      [
        "- one",
        "- two",
        "  - nested **two.a**",
        "  - nested two.b",
        "    1. deep ordered",
        "    2. deep ordered two",
        "- three",
      ].join("\n"),
    );
    const rustList =
      "<ul>\n<li>one</li>\n<li>two\n<ul>\n<li>nested <strong>two.a</strong></li>\n<li>nested two.b\n<ol>\n<li>deep ordered</li>\n<li>deep ordered two</li>\n</ol>\n</li>\n</ul>\n</li>\n<li>three</li>\n</ul>";
    expect(rustFixture.html).toContain(rustList);
    expect(normalizeHtml(nestedList)).toBe(normalizeHtml(rustList));

    const links = renderClientMarkdown(
      "a [relative link](docs/guide.md#install), an [external link](https://example.com/path?q=1), a [mail link](mailto:someone@example.com), a [section link](#tables), a [script link](javascript:alert(1)) and <https://example.org>",
    );
    expect(links).toContain('<a href="docs/guide.md#install">relative link</a>');
    expect(links).toContain('<a href="https://example.com/path?q=1">external link</a>');
    expect(links).toContain('<a href="mailto:someone@example.com">mail link</a>');
    expect(links).toContain('<a href="#tables">section link</a>');
    expect(links).toContain('<a href="#">script link</a>');
    expect(links).toContain('<a href="https://example.org">https://example.org</a>');

    const code = renderClientMarkdown("```rust\nfn main() {\n    println!(\"hello <world> & \\\"friends\\\"\");\n}\n```");
    expect(rustFixture.html).toContain('<pre><code class="language-rust">');
    expect(code).toContain('<pre><code class="language-rust">fn main() {');
  });
});
