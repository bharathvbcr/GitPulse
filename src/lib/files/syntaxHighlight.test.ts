// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { expectWithinBudget, STRESS_TIMEOUT_MS } from "../__tests__/perfBudget";
import { detectLanguageFromPath, detectLanguageHintFromPath, tokenizeLine, tokenizeLineWithCarry, tokenClass } from "./syntaxHighlight";
import { EXTRA_LANGUAGES, type ExtraLanguage } from "./languageRules";

describe("syntaxHighlight", () => {
  it("detects languages accurately from file extensions", () => {
    expect(detectLanguageFromPath("src/App.svelte")).toBe("svelte");
    expect(detectLanguageFromPath("src/main.rs")).toBe("rust");
    expect(detectLanguageFromPath("src/lib/test.ts")).toBe("typescript");
    expect(detectLanguageFromPath("index.js")).toBe("javascript");
    expect(detectLanguageFromPath("package.json")).toBe("json");
    expect(detectLanguageFromPath("README.md")).toBe("markdown");
    expect(detectLanguageFromPath("styles.css")).toBe("css");
    expect(detectLanguageFromPath("script.py")).toBe("python");
    expect(detectLanguageFromPath("server.go")).toBe("go");
    expect(detectLanguageFromPath("query.sql")).toBe("sql");
    expect(detectLanguageFromPath("Dockerfile")).toBe("shell");
    expect(detectLanguageFromPath("unknown.xyz")).toBe("plaintext");
  });

  it("asks the Rust highlighter by the name it knows, and changes no answer there already was", () => {
    const hints: Record<string, string> = {
      "src/Main.java": "java",
      "src/App.kt": "kotlin",
      "build.gradle.kts": "kotlin",
      "Sources/View.swift": "swift",
      "lib/tasks.rb": "ruby",
      Gemfile: "ruby",
      "win\\path\\Rakefile": "ruby",
      "win\\path\\Model.CS": "csharp",
      "public/index.php": "php",
      "Dockerfile": "shell",
      "src/app.tsx": "typescript",
      "fix.patch": "diff",
      "src/App.scala": "scala",
      "lib/x.pl": "perl",
      "src/view.m": "objective-c",
      "src/view.MM": "objective-c++",
    };
    for (const [path, hint] of Object.entries(hints)) {
      expect(detectLanguageHintFromPath(path), path).toBe(hint);
    }
    for (const path of ["", "LICENSE", "notes.txt", "server.log", "data.csv", "pkg.java/README", "bin/php", "r"]) {
      expect(detectLanguageHintFromPath(path), path).toBe("plaintext");
    }
  });

  it("recognises more files by extension, whole name and compound name", () => {
    const table: Record<string, string> = {
      "src/Main.java": "java", "app.kt": "kotlin", "View.swift": "swift", "a/b.CS": "csharp", "index.php": "php",
      "lib/x.rb": "ruby", "init.lua": "lua", "main.tf": "hcl", "a.proto": "protobuf", "App.vue": "vue", "x.ps1": "powershell",
      "Gemfile": "ruby", "Jenkinsfile": "groovy", "CMakeLists.txt": "cmake", "go.mod": "go", "Cargo.lock": "toml",
      ".bashrc": "shell", ".gitignore": "ignore", ".prettierrc": "json", ".env.local": "toml", "Dockerfile.dev": "shell",
      "BUILD": "python", "x.ipynb": "json", "x.csproj": "xml", "types.pyi": "python", "rules.mk": "makefile",
    };
    for (const [path, language] of Object.entries(table)) expect(detectLanguageFromPath(path), path).toBe(language);
  });

  it("still answers as before for every name it already knew, and plain text for the rest", () => {
    for (const path of ["notes.txt", "build", "bin/build", "LICENSE", "a.b/file", "x.log", "", "photo.png"]) {
      expect(detectLanguageFromPath(path), path).toBe("plaintext");
    }
    expect(detectLanguageFromPath("Makefile")).toBe("shell");
    expect(detectLanguageFromPath("a.env")).toBe("toml");
    expect(detectLanguageFromPath("x.scss")).toBe("css");
  });

  it("colours a listed language by its own comment, string and keyword rules", () => {
    const kinds = (line: string, language: Parameters<typeof tokenizeLine>[1]) =>
      tokenizeLine(line, language).filter((t) => t.type !== "text").map((t) => [t.text, t.type]);
    expect(kinds("local x = 1 -- note", "lua")).toEqual([["local", "keyword"], ["=", "operator"], ["1", "number"], ["-- note", "comment"]]);
    expect(kinds("def a # b", "ruby")).toEqual([["def", "keyword"], ["# b", "comment"]]);
    // `//` is an operator here, not a comment, and `'` is not a string.
    expect(kinds("x // y", "julia")).toEqual([["//", "operator"]]);
    expect(kinds("(quote 'a)", "lisp").some(([, type]) => type === "string")).toBe(false);
    expect(kinds("SET x=1", "bat")[0]).toEqual(["SET", "keyword"]);
    const opened = tokenizeLineWithCarry("--[[ block", "lua");
    expect(opened.carry).toMatchObject({ close: "]]", type: "comment" });
    expect(tokenizeLineWithCarry("still ]] x", "lua", opened.carry).tokens[0]).toEqual({ text: "still ]]", type: "comment" });
  });

  it("reproduces every line exactly in every listed language, whatever is in it", () => {
    const hostile = ["", "@#$%^&*()", "\"'`", "/* -- # ; % REM", "<a b='c'> <!-- --[[ {{!-- \\begin{comment}", "caf\u00e9 \u{1F600}\t0x1F 1.2e5"];
    for (const language of Object.keys(EXTRA_LANGUAGES) as ExtraLanguage[]) {
      for (const line of hostile) expect(tokenizeLine(line, language).map((t) => t.text).join(""), language).toBe(line);
    }
  });

  it("tokenizes typescript / javascript keywords and types", () => {
    const tokens = tokenizeLine("const count: number = 42;", "typescript");
    expect(tokens.some((t) => t.text === "const" && t.type === "keyword")).toBe(true);
    expect(tokens.some((t) => t.text === "number" && t.type === "type")).toBe(true);
    expect(tokens.some((t) => t.text === "42" && t.type === "number")).toBe(true);
  });

  it("tokenizes rust fn, types, and comments", () => {
    const tokens = tokenizeLine("pub fn calculate(val: u32) -> Result<String, Error> { // compute", "rust");
    expect(tokens.some((t) => t.text === "pub" && t.type === "keyword")).toBe(true);
    expect(tokens.some((t) => t.text === "fn" && t.type === "keyword")).toBe(true);
    expect(tokens.some((t) => t.text === "u32" && t.type === "type")).toBe(true);
    expect(tokens.some((t) => t.text === "Result" && t.type === "type")).toBe(true);
    expect(tokens.some((t) => t.text.includes("// compute") && t.type === "comment")).toBe(true);
  });

  it("tokenizes json keys and values", () => {
    const tokens = tokenizeLine('  "version": "1.0.0",', "json");
    expect(tokens.some((t) => t.text === '"version"' && t.type === "property")).toBe(true);
    expect(tokens.some((t) => t.text === '"1.0.0"' && t.type === "string")).toBe(true);
  });

  it("handles empty line and plain text cleanly", () => {
    expect(tokenizeLine("", "typescript")).toEqual([]);
    expect(tokenizeLine("hello world", "plaintext")).toEqual([{ text: "hello world", type: "text" }]);
  });

  it("returns appropriate classes for token types", () => {
    expect(tokenClass("keyword")).toContain("text-syntax-keyword");
    expect(tokenClass("type")).toContain("text-syntax-type");
    expect(tokenClass("string")).toContain("text-syntax-string");
    expect(tokenClass("comment")).toContain("italic");
  });

  it("colours only with theme-aware roles, never a palette shade or an opacity modifier", () => {
    const types = [
      "keyword", "type", "string", "comment", "number", "function", "operator",
      "tag", "attribute", "property", "punctuation", "regex", "variable", "text",
    ] as const;
    for (const type of types) {
      const colours = tokenClass(type).split(/\s+/).filter((token) => token.startsWith("text-"));
      expect(colours, type).toHaveLength(1);
      expect(colours[0], type).toMatch(/^text-(syntax-[a-z]+|faint|textPrimary(\/90)?)$/);
    }
  });
});

/** Concatenating a line's tokens must always reproduce the line exactly. */
function assertLossless(line: string, language: Parameters<typeof tokenizeLine>[1]): void {
  const tokens = tokenizeLine(line, language);
  expect(tokens.map((t) => t.text).join("")).toBe(line);
}

function typeOf(line: string, language: Parameters<typeof tokenizeLine>[1], text: string) {
  return tokenizeLine(line, language).find((t) => t.text === text)?.type;
}

describe("syntaxHighlight — diff lines", () => {
  it("colours added, removed and hunk lines distinctly", () => {
    expect(tokenizeLine("+added line", "diff")[0].type).toBe("attribute");
    expect(tokenizeLine("-removed line", "diff")[0].type).toBe("operator");
    expect(tokenizeLine("@@ -1,4 +1,6 @@", "diff")[0].type).toBe("type");
    expect(tokenizeLine(" context line", "diff")[0].type).toBe("text");
  });

  it("keeps the whole diff line as one token so nothing is dropped", () => {
    for (const line of ["+a", "-b", "@@ x @@", " c", ""]) {
      assertLossless(line, "diff");
    }
  });
});

describe("syntaxHighlight — comments", () => {
  it("treats a closed HTML comment as a comment and resumes after it", () => {
    const line = '<!-- note --><div class="x">';
    const tokens = tokenizeLine(line, "html");
    expect(tokens[0]).toEqual({ text: "<!-- note -->", type: "comment" });
    assertLossless(line, "html");
  });

  it("treats an unterminated HTML comment as comment to end of line", () => {
    const line = "<!-- unterminated";
    expect(tokenizeLine(line, "html")).toEqual([{ text: line, type: "comment" }]);
  });

  it("treats a closed block comment as a comment and resumes after it", () => {
    const line = "const a = /* why */ 1;";
    expect(typeOf(line, "typescript", "/* why */")).toBe("comment");
    assertLossless(line, "typescript");
  });

  it("treats an unterminated block comment as comment to end of line", () => {
    const line = "/* unterminated";
    expect(tokenizeLine(line, "typescript")).toEqual([{ text: line, type: "comment" }]);
  });
});

describe("syntaxHighlight — string literals", () => {
  it("handles each quote style", () => {
    for (const line of ['const a = "x";', "const a = 'x';", "const a = `x`;"]) {
      const string = tokenizeLine(line, "typescript").find((t) => t.type === "string");
      expect(string, line).toBeDefined();
      assertLossless(line, "typescript");
    }
  });

  it("does not end a string at an escaped quote", () => {
    const line = 'const a = "he said \\"hi\\" ok";';
    const string = tokenizeLine(line, "typescript").find((t) => t.type === "string");
    // The escaped quotes are inside the literal, so it does not stop at the first one.
    expect(string?.text.startsWith('"he said')).toBe(true);
    assertLossless(line, "typescript");
  });

  it("treats an unterminated string as running to end of line", () => {
    const line = 'const a = "never closed';
    const string = tokenizeLine(line, "typescript").find((t) => t.type === "string");
    expect(string?.text).toBe('"never closed');
    assertLossless(line, "typescript");
  });
});

describe("syntaxHighlight — numbers", () => {
  it("recognises integers, floats and leading-dot floats", () => {
    expect(typeOf("let a = 42;", "typescript", "42")).toBe("number");
    expect(typeOf("let a = 3.14;", "typescript", "3.14")).toBe("number");
    const leading = tokenizeLine("let a = .5;", "typescript").find((t) => t.type === "number");
    expect(leading?.text).toBe(".5");
  });
});

describe("syntaxHighlight — language-specific keywords", () => {
  it("recognises keywords per language and not across languages", () => {
    expect(typeOf("fn main() {}", "rust", "fn")).toBe("keyword");
    expect(typeOf("def main():", "python", "def")).toBe("keyword");
    expect(typeOf("func main() {}", "go", "func")).toBe("keyword");
    // SQL keywords are matched case-insensitively.
    expect(typeOf("select * from t", "sql", "select")).toBe("keyword");
    expect(typeOf("SELECT * FROM t", "sql", "SELECT")).toBe("keyword");
    // A Rust keyword is not a TypeScript keyword.
    expect(typeOf("fn main() {}", "typescript", "fn")).not.toBe("keyword");
  });

  it("keeps a Svelte rune as one token, typed by how it is used", () => {
    // A called rune is reported as a function, because the call check runs
    // before the rune check. A bare rune reference takes the keyword branch.
    expect(typeOf("let a = $state(0);", "svelte", "$state")).toBe("function");
    expect(typeOf("let a = $props;", "svelte", "$props")).toBe("keyword");
  });

  it("marks at-rules as attributes where '@' starts a word", () => {
    // '@' only begins a word in svelte and css; elsewhere it is an operator
    // and the following identifier is tokenized separately.
    expect(typeOf("@tailwind base;", "css", "@tailwind")).toBe("attribute");
    expect(typeOf("@apply px-3;", "css", "@apply")).toBe("attribute");
    // Followed by '(' the call check wins, same ordering as a called rune.
    expect(typeOf("@media (min-width: 40rem) {", "css", "@media")).toBe("function");
    expect(typeOf("@Component class X {}", "typescript", "@")).toBe("operator");
    expect(typeOf("@Component class X {}", "typescript", "Component")).toBe("type");
  });

  it("terminates on an at-rule instead of looping forever", () => {
    // Regression: '@' could start a word but was not a word character, so the
    // scanner never advanced — an empty word, `i` unchanged, and a token array
    // that grew until the process ran out of memory. Every CSS file with
    // `@media`, `@import` or `@tailwind` hung the viewer, including this
    // repository's own app.css.
    for (const line of [
      "@tailwind base;",
      "@media (min-width: 40rem) {",
      "@import url(x);",
      "@",
      "@ ",
      "@@",
      "@-",
    ]) {
      const started = Date.now();
      const tokens = tokenizeLine(line, "css");
      expectWithinBudget(Date.now() - started, 200, `tokenize ${line}`);
      expect(tokens.length, `${line} produced no tokens`).toBeGreaterThan(0);
      expect(tokens.map((t) => t.text).join("")).toBe(line);
    }
    // Svelte allows '@' as a word start too, so it had the same defect.
    expect(tokenizeLine("@const x", "svelte").map((t) => t.text).join("")).toBe("@const x");
  }, STRESS_TIMEOUT_MS);

  it("marks yaml and css keys as properties", () => {
    // The scanner treats ':' as a word character, so the key token carries the
    // colon. Before this was accounted for, the property branch tested the
    // character *after* the word and could never match — every YAML key and
    // CSS property rendered as plain text.
    expect(typeOf("name: value", "yaml", "name:")).toBe("property");
    expect(typeOf("color: red;", "css", "color:")).toBe("property");
    // A word without a colon is not a property.
    expect(typeOf("name value", "yaml", "name")).not.toBe("property");
  });
});

describe("syntaxHighlight — json", () => {
  it("distinguishes a key from a string value", () => {
    const line = '{"key": "value"}';
    expect(typeOf(line, "json", '"key"')).toBe("property");
    expect(typeOf(line, "json", '"value"')).toBe("string");
    assertLossless(line, "json");
  });

  it("tolerates whitespace between a key and its colon", () => {
    expect(typeOf('{"key"  : 1}', "json", '"key"')).toBe("property");
  });

  it("recognises literals and negative numbers", () => {
    expect(typeOf('{"a": true}', "json", "true")).toBe("keyword");
    expect(typeOf('{"a": null}', "json", "null")).toBe("keyword");
    expect(typeOf('{"a": -12.5}', "json", "-12.5")).toBe("number");
  });

  it("does not end a json string at an escaped quote", () => {
    const line = '{"a": "x\\"y"}';
    assertLossless(line, "json");
  });
});

describe("syntaxHighlight — token classes", () => {
  it("gives every token type a distinct, non-empty class", () => {
    const types = [
      "keyword", "type", "string", "comment", "number", "function", "operator",
      "tag", "attribute", "property", "punctuation", "regex", "variable", "text",
    ] as const;
    const classes = types.map((t) => tokenClass(t));
    for (const [index, cls] of classes.entries()) {
      expect(cls, types[index]).toBeTruthy();
    }
    // "text" is the fallback; every other type is visually distinguishable.
    const distinct = new Set(classes.slice(0, -1));
    expect(distinct.size).toBe(types.length - 1);
  });
});

describe("syntaxHighlight — losslessness", () => {
  it("never drops or invents characters, in any language", () => {
    const samples: Array<[string, Parameters<typeof tokenizeLine>[1]]> = [
      ["", "typescript"],
      ["   ", "typescript"],
      ["const x = { a: [1, 2], b: `t${x}` }; // done", "typescript"],
      ["fn main() -> Result<(), String> { Ok(()) }", "rust"],
      ["SELECT a, b FROM t WHERE c = 'x';", "sql"],
      ["<div class=\'a\' data-x=\'1\'>text</div>", "html"],
      ["key: [1, 2] # comment", "yaml"],
      ["héllo = '日本語' # 👩‍👩‍👧‍👦", "toml"],
      ["a".repeat(5000), "typescript"],
    ];
    for (const [line, language] of samples) {
      assertLossless(line, language);
    }
  });
});

describe("syntaxHighlight — termination invariant", () => {
  // The at-rule hang came from a scan whose entry condition accepted a
  // character its continuation class rejected, so the index never advanced.
  //
  // The rest of the codebase was audited for the same shape and is clean: this
  // file's other scans use matching entry and continuation classes;
  // diff/wordDiff.ts advances unconditionally before its inner loop and
  // already carried a token bound; and the Rust percent-decode
  // (analyzer/coverage.rs) and base64 encoder (engine/git_reader.rs) advance
  // in every branch. syntaxHighlight was the only outlier.
  //
  // This asserts the property directly, for every language, so a future
  // divergence fails here instead of hanging the viewer.
  const LANGUAGES = [
    "typescript", "javascript", "rust", "svelte", "html", "css", "json",
    "yaml", "markdown", "python", "go", "shell", "c", "cpp", "sql", "toml",
    "xml", "diff", "plaintext",
  ] as const;

  it("terminates and stays lossless for every single character, in every language", () => {
    const chars: string[] = [];
    for (let code = 32; code < 127; code += 1) chars.push(String.fromCharCode(code));
    chars.push("\t", "é", "日", "👩", "\u200b");

    for (const language of LANGUAGES) {
      for (const char of chars) {
        // Bare, doubled, and with a trailing space: a scan that stalls on the
        // character alone may still advance when something follows it.
        for (const line of [char, char + char, `${char} `, ` ${char}`]) {
          const started = Date.now();
          const tokens = tokenizeLine(line, language);
          expect(
            Date.now() - started,
            `${language} stalled on ${JSON.stringify(line)}`,
          ).toBeLessThan(500);
          expect(
            tokens.map((t) => t.text).join(""),
            `${language} altered ${JSON.stringify(line)}`,
          ).toBe(line);
        }
      }
    }
  });

  it("terminates on pathological repetition", () => {
    for (const language of LANGUAGES) {
      for (const line of ["@".repeat(200), '"'.repeat(200), "/*".repeat(200), ":".repeat(200)]) {
        const started = Date.now();
        expect(tokenizeLine(line, language).map((t) => t.text).join("")).toBe(line);
        expectWithinBudget(Date.now() - started, 100, `tokenize ${language}`);
      }
    }
  }, STRESS_TIMEOUT_MS);
});
