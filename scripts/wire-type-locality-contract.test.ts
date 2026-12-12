import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * Wire-shaped types belong in modules, not inside components.
 *
 * A payload type declared in a `.svelte` file cannot be reached by
 * `check:types`, which needs a module to point at. Worse, the same shape then
 * tends to get declared more than once — and structural copies cannot fail on
 * drift, because each is assignable to whatever the others say. Every instance
 * found so far had gone stale:
 *
 *   - TerminalRunResult, declared three times (twice named, once inline).
 *   - GitHubContext, in two components with disjoint halves of one struct.
 *   - ConflictChunk, in the component, in its test, and in Rust — both
 *     TypeScript copies missing seven CRLF fields Rust had always sent.
 *   - CommitDetailsPayload, four fields behind the canonical CommitDetails.
 *   - FileBlobPayload, a byte-identical copy of FileBlob.
 *
 * The heuristic is snake_case property names: the frontend writes camelCase,
 * so a snake_case field in a declaration means it is mirroring a serde struct.
 * One is enough — a mirror of `RebaseStep { commit_id, action }` carries
 * exactly one — and at the time this was tightened from two, it flagged
 * nothing new, so the stricter rule cost nothing to adopt.
 */
const COMPONENT_ROOT = fileURLToPath(new URL("../src/", import.meta.url));

/**
 * Components allowed to declare a wire-shaped type locally, with why.
 * Empty on purpose: every case found so far was a bug, so a new entry should
 * take an argument, not a shrug.
 */
const ALLOWED = new Map<string, string>();

const DECLARATION =
  /(?:^|\n)\s*(?:export\s+)?(?:interface|type)\s+(\w+)\s*(?:extends\s+[\w,\s]+)?[={]/g;

function svelteFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...svelteFiles(full));
    else if (entry.isFile() && entry.name.endsWith(".svelte")) out.push(full);
  }
  return out;
}

/** Balanced `{...}` body starting at or after `from`, or "" if unbalanced. */
function body(source: string, from: number): string {
  const open = source.indexOf("{", from);
  if (open === -1) return "";
  let depth = 0;
  for (let i = open; i < source.length; i += 1) {
    if (source[i] === "{") depth += 1;
    else if (source[i] === "}") {
      depth -= 1;
      if (depth === 0) return source.slice(open, i);
    }
  }
  return "";
}

function wireShapedTypesIn(source: string): string[] {
  const found: string[] = [];
  for (const match of source.matchAll(DECLARATION)) {
    // A declaration that ends before any brace opens (`type Invoke = <T>(...)
    // => Promise<T>;`) has no body; the next brace belongs to whatever follows.
    const declared = (match.index ?? 0) + match[0].length - 1;
    const open = source.indexOf("{", declared);
    if (open === -1 || source.slice(declared, open).includes(";")) continue;
    const fields = new Set(
      [...body(source, match.index ?? 0).matchAll(/^\s*(\w+_\w+)\s*\??\s*:/gm)].map((f) => f[1]),
    );
    if (fields.size >= 1) found.push(match[1]);
  }
  return found;
}

/**
 * The anonymous form of the same bug: an inline object literal as the type
 * argument to invoke() or listen(), which mirrors a payload without naming it.
 * Every one found was a partial mirror of a type that already had a canonical
 * interface — `invoke<{ text: string }>` for the 15-field AiGeneration,
 * `invoke<{ rows: ... }>` for CommitGraphPayload, and three event payloads.
 */
const INLINE_PAYLOAD = /\b(?:invoke|listen)\s*<\s*\{/g;

/** Every .ts and .svelte file that is not a test. */
function frontendFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...frontendFiles(full));
    else if (
      entry.isFile() &&
      (entry.name.endsWith(".svelte") || entry.name.endsWith(".ts")) &&
      !/\.(test|spec)\.ts$/.test(entry.name)
    ) {
      out.push(full);
    }
  }
  return out;
}

describe("IPC and event payloads are named, not inlined", () => {
  it("has no invoke or listen call typed with an inline object literal", () => {
    const offenders: string[] = [];
    for (const file of frontendFiles(COMPONENT_ROOT)) {
      const source = readFileSync(file, "utf8");
      for (const match of source.matchAll(INLINE_PAYLOAD)) {
        const line = source.slice(0, match.index).split("\n").length;
        offenders.push(`${path.relative(COMPONENT_ROOT, file)}:${line}`);
      }
    }
    expect(
      offenders,
      "name the payload in a types module so check:types can compare it",
    ).toEqual([]);
  });

  it("detects an inline payload when there is one", () => {
    // The heuristic guards itself, as above.
    expect('await invoke<{ a: string }>("cmd_x")'.match(INLINE_PAYLOAD)).toHaveLength(1);
    expect('await listen<{ a: string }>("evt")'.match(INLINE_PAYLOAD)).toHaveLength(1);
    expect('await invoke<NamedPayload>("cmd_x")'.match(INLINE_PAYLOAD)).toBeNull();
  });
});

/**
 * Wire-shaped type names declared in more than one source file.
 *
 * The component check above cannot see two `.ts` modules that each declare the
 * same payload: both are "in a module", yet structural typing lets either copy
 * drift from Rust without failing anything. Keys are type names, values the
 * files declaring them.
 */
function duplicateWireTypes(sources: ReadonlyMap<string, string>): Map<string, string[]> {
  const declaredIn = new Map<string, string[]>();
  for (const [file, source] of sources) {
    for (const name of new Set(wireShapedTypesIn(source))) {
      declaredIn.set(name, [...(declaredIn.get(name) ?? []), file]);
    }
  }
  return new Map([...declaredIn].filter(([, files]) => files.length > 1));
}

describe("a wire type has one declaring module", () => {
  it("detects the same payload declared in two modules", () => {
    const sources = new Map([
      ["a.ts", "export interface Dup {\n  commit_id: string;\n}\n"],
      ["b.ts", "interface Dup {\n  commit_id: string;\n}\n"],
      ["c.ts", "export interface Solo {\n  commit_id: string;\n}\n"],
      ["d.ts", "export interface Plain {\n  commitId: string;\n}\nexport interface Plain2 {\n  commitId: string;\n}\n"],
      ["e.ts", "export interface Plain {\n  commitId: string;\n}\n"],
    ]);
    expect([...duplicateWireTypes(sources)]).toEqual([["Dup", ["a.ts", "b.ts"]]]);
  });

  it("has no wire-shaped type declared in two frontend files", () => {
    const sources = new Map(
      frontendFiles(COMPONENT_ROOT).map((file) => [
        path.relative(COMPONENT_ROOT, file),
        readFileSync(file, "utf8"),
      ]),
    );
    expect(sources.size).toBeGreaterThan(100);
    expect(
      Object.fromEntries(duplicateWireTypes(sources)),
      "declare the payload once in a types module and import it everywhere else",
    ).toEqual({});
  });
});

describe("wire types live in modules, not components", () => {
  const components = svelteFiles(COMPONENT_ROOT);

  it("finds components to scan at all", () => {
    expect(components.length).toBeGreaterThan(30);
  });

  it("detects a wire-shaped declaration when there is one", () => {
    // Guards the heuristic itself: without this, a broken regex would report
    // a clean tree forever.
    expect(
      wireShapedTypesIn("<script>\n  interface P {\n    a_b: string;\n    c_d: number;\n  }\n</script>"),
    ).toEqual(["P"]);
    // A single snake_case field is enough, as RebaseStep would have.
    expect(
      wireShapedTypesIn("<script>\n  interface R {\n    commit_id: string;\n    action: string;\n  }\n</script>"),
    ).toEqual(["R"]);
    // camelCase is the frontend's own vocabulary and must not trip it.
    expect(
      wireShapedTypesIn("<script>\n  interface Q {\n    aB: string;\n    cD: number;\n  }\n</script>"),
    ).toEqual([]);
  });

  it("has no component declaring a serde payload shape", () => {
    const offenders: string[] = [];
    for (const file of components) {
      const rel = path.relative(COMPONENT_ROOT, file);
      if (ALLOWED.has(rel)) continue;
      for (const name of wireShapedTypesIn(readFileSync(file, "utf8"))) {
        offenders.push(`${rel}: ${name}`);
      }
    }
    expect(
      offenders,
      "move these into a types module and add them to check:types' CONTRACTS",
    ).toEqual([]);
  });

  it("keeps the exemption list from outliving its components", () => {
    const known = new Set(components.map((f) => path.relative(COMPONENT_ROOT, f)));
    expect([...ALLOWED.keys()].filter((f) => !known.has(f))).toEqual([]);
  });
});
