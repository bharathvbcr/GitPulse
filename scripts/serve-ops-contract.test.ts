import { existsSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * GitPulse is a *consumer* of Manvi's serve seam; Manvi owns it.
 *
 * `contracts/serve.ops.schema.json` is generated from the Go wire types in
 * `manvi/serve` (and held to them by a Go test there). This file holds the
 * Rust side to that contract: what GitPulse sends must be declared, and the
 * ops GitPulse names must be served.
 *
 * It exists because `scope.allowed_commands` was sent by Rust for a release
 * while Go had no field for it. Go ignores unknown fields on purpose (host and
 * harness ship separately), so the drop was silent and every task-authorised
 * command was demoted to `command.not_allowed`. Runtime strictness is the
 * wrong cure; a build-time check against the shared description is the right
 * one. The Rust sources are read as text, the way the other contract tests do,
 * so no cargo build stands between a developer and the failure.
 */

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const read = (...parts: string[]) => readFileSync(path.join(REPO, ...parts), "utf8");

interface Field {
  type: string;
  required: boolean;
  fields?: Record<string, Field>;
  items?: Field;
}
interface ServeContract {
  protocol: number;
  ops: { always: string[]; optional: string[] };
  types: Record<string, Field>;
}

const contract: ServeContract = JSON.parse(read("contracts", "serve.ops.schema.json"));
const policyRs = read("src-tauri", "src", "harness", "policy.rs");
const protocolRs = read("src-tauri", "src", "harness", "protocol.rs");
const sidecarRs = read("src-tauri", "src", "harness", "sidecar.rs");
const gateRs = read("src-tauri", "src", "workbench", "verification_gate.rs");
const proposalsRs = read("src-tauri", "src", "workbench", "intake_proposals.rs");
const workbenchRs = read("src-tauri", "src", "workbench.rs");

/**
 * Where the Rust literal, comment or char starting at `i` ends, or `i` when
 * none starts there. Braces and semicolons inside these do not count when a
 * test item's extent is measured. (A lifetime such as `'a` is not a literal.)
 */
function literalEnd(text: string, i: number): number {
  const c = text[i];
  if (c === "/" && text[i + 1] === "/") {
    const nl = text.indexOf("\n", i);
    return nl < 0 ? text.length : nl;
  }
  if (c === "/" && text[i + 1] === "*") {
    let depth = 0;
    for (let j = i; j < text.length - 1; j++) {
      const pair = text.slice(j, j + 2);
      if (pair === "/*") (depth++, j++);
      else if (pair === "*/") {
        j++;
        if (--depth === 0) return j + 1;
      }
    }
    return text.length;
  }
  if (c === "r") {
    const raw = /r(#*)"/y;
    raw.lastIndex = i;
    const open = raw.exec(text);
    if (open) {
      const close = text.indexOf(`"${open[1]}`, i + open[0].length);
      return close < 0 ? text.length : close + 1 + open[1].length;
    }
    return i;
  }
  if (c === '"') {
    for (let j = i + 1; j < text.length; j++) {
      if (text[j] === "\\") j++;
      else if (text[j] === '"') return j + 1;
    }
    return text.length;
  }
  if (c === "'") {
    const ch = /'(?:\\u\{[0-9a-fA-F_]+\}|\\x[0-9a-fA-F]{2}|\\.|[^\\'\n])'/y;
    ch.lastIndex = i;
    const m = ch.exec(text);
    return m ? i + m[0].length : i;
  }
  return i;
}

/** The index just past the `}` that closes the `{` at `open`. */
function blockEnd(text: string, open: number): number {
  let depth = 0;
  for (let i = open; i < text.length; ) {
    const lit = literalEnd(text, i);
    if (lit > i) {
      i = lit;
      continue;
    }
    if (text[i] === "{") depth++;
    else if (text[i] === "}" && --depth === 0) return i + 1;
    i++;
  }
  return text.length;
}

/** The index just past the item starting at `from`: up to its `;`, or through its `{ .. }` body. */
function itemEnd(text: string, from: number): number {
  let parens = 0;
  for (let i = from; i < text.length; ) {
    const lit = literalEnd(text, i);
    if (lit > i) {
      i = lit;
      continue;
    }
    const c = text[i];
    if (c === "(" || c === "[") parens++;
    else if (c === ")" || c === "]") parens--;
    else if (c === ";" && parens <= 0) return i + 1;
    else if (c === "{" && parens <= 0) return blockEnd(text, i);
    i++;
  }
  return text.length;
}

/**
 * `text` without the items a `#[cfg(test)]` / `#[cfg(all(test, ..))]`
 * attribute puts out of the production build: a `mod x;` declaration (its body
 * is another file), an inline `mod x { .. }` (to its closing brace), a test-only
 * `fn`, `const` or statement. Everything around them is kept, so code after a
 * test module is still scanned. Line breaks are kept so positions stay put.
 */
function withoutTestItems(text: string): string {
  const attr = /#\[cfg\((?:all\()?test\b[^\n]*\]/y;
  let out = "";
  for (let i = 0; i < text.length; ) {
    const lit = literalEnd(text, i);
    if (lit > i) {
      out += text.slice(i, lit);
      i = lit;
      continue;
    }
    attr.lastIndex = i;
    const found = text[i] === "#" ? attr.exec(text) : null;
    if (!found) {
      out += text[i++];
      continue;
    }
    const end = itemEnd(text, i + found[0].length);
    out += text.slice(i, end).replace(/[^\n]/g, "");
    i = end;
  }
  return out;
}

/**
 * The production text of every `src-tauri/src/harness/*.rs` file, by file name.
 * Test items are removed, not the rest of the file after them: they name ops as
 * literals on purpose, to talk to fakes, and `*_tests.rs` files are skipped.
 */
function harnessProduction(): Map<string, string> {
  const dir = path.join(REPO, "src-tauri", "src", "harness");
  const files = new Map<string, string>();
  for (const name of readdirSync(dir).filter((f) => f.endsWith(".rs") && !/_tests?\.rs$/.test(f))) {
    files.set(name, withoutTestItems(readFileSync(path.join(dir, name), "utf8")));
  }
  return files;
}

/**
 * Op-shaped string literals passed as the op argument of a sidecar call:
 * `x.call("a.b", ..)`, `call_typed::<T>("a.b", ..)`, `call_in_slot(owner, "a.b", ..)`.
 * An op is `hello` or dotted lowercase words, which a path or message is not.
 */
const OP_LITERAL_ARG = /\bcall\w*(?:::<[^>]*>)?\(\s*(?:&?(?:mut\s+)?[\w.:]+\s*,\s*){0,2}"(hello|[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+)"/g;

function literalOpCalls(source: string): string[] {
  return [...source.matchAll(OP_LITERAL_ARG)].map((m) => m[1]);
}

const declared = (type: string) => Object.keys(contract.types[type].fields ?? {});

/** Text from `start` to the first line that is exactly the closing brace. */
function block(source: string, start: RegExp): string {
  const at = source.search(start);
  expect(at, `${start} not found`).toBeGreaterThanOrEqual(0);
  const rest = source.slice(at);
  const end = rest.search(/\n\}\n/);
  expect(end, `${start} has no closing brace`).toBeGreaterThan(0);
  return rest.slice(0, end);
}

/** Field names of a Rust struct, skipping doc comments and attributes. */
function structFields(source: string, name: string): string[] {
  const body = block(source, new RegExp(`pub(?:\\(crate\\))? struct ${name} \\{`));
  return [...body.matchAll(/^\s+pub (\w+):/gm)].map((m) => m[1]);
}

/** Top-level keys of the `json!({ ... })` literal plus every `params["key"] =` assignment in a function. */
function paramKeys(fn: string): string[] {
  const start = fn.search(/json!\(\{/);
  expect(start, "params json! literal not found").toBeGreaterThanOrEqual(0);
  const openBrace = fn.indexOf("{", start);
  let depth = 0;
  let end = -1;
  let inString = false;
  let escaped = false;
  let topLevel = "";
  for (let i = openBrace; i < fn.length; i++) {
    const ch = fn[i];
    if (inString) {
      if (depth === 1) topLevel += ch;
      if (escaped) {
        escaped = false;
      } else if (ch === "\\") {
        escaped = true;
      } else if (ch === '"') {
        inString = false;
      }
      continue;
    }
    if (ch === '"') {
      inString = true;
      if (depth === 1) topLevel += ch;
      continue;
    }
    if (ch === "{") {
      depth++;
      if (depth > 1) topLevel += " ";
      continue;
    }
    if (ch === "}") {
      depth--;
      if (depth === 0) {
        end = i;
        break;
      }
      continue;
    }
    if (depth === 1) topLevel += ch;
  }
  expect(end, "params json! closing brace not found").toBeGreaterThan(openBrace);
  const keys = [...topLevel.matchAll(/"(\w+)"\s*:/g)].map((m) => m[1]);
  keys.push(...[...fn.matchAll(/params\["(\w+)"\]\s*=/g)].map((m) => m[1]));
  return keys;
}

function undeclared(sent: string[], type: string): string[] {
  const known = new Set(declared(type));
  return sent.filter((key) => !known.has(key));
}

function missingRequired(sent: string[], type: string): string[] {
  const have = new Set(sent);
  return Object.entries(contract.types[type].fields ?? {})
    .filter(([name, field]) => field.required && !have.has(name))
    .map(([name]) => name);
}

describe("the serve contract", () => {
  it("is for the protocol this build speaks", () => {
    const pinned = /pub const PROTOCOL_VERSION: i64 = (\d+);/.exec(protocolRs);
    expect(pinned).not.toBeNull();
    expect(contract.protocol).toBe(Number(pinned![1]));
  });

  it("matches Manvi's copy when Manvi is checked out beside this repo", () => {
    const roots = [process.env.GITPULSE_MANVI_ROOT, path.resolve(REPO, "..", "Manvi"), path.resolve(REPO, "..", "..", "..", "..", "Manvi")];
    const manvi = roots.find((root) => root && existsSync(path.join(root, "contracts", "serve.ops.schema.json")));
    if (!manvi) return; // not checked out: nothing to compare, and the checks below still run
    expect(read("contracts", "serve.ops.schema.json")).toBe(readFileSync(path.join(manvi, "contracts", "serve.ops.schema.json"), "utf8"));
  });
});

describe("what GitPulse sends is declared by the contract", () => {
  it("HostScope declares every field Rust serializes", () => {
    const fields = structFields(policyRs, "HostScope");
    expect(fields).toEqual(expect.arrayContaining(["task_id", "allowed_commands"]));
    expect(undeclared(fields, "HostScope")).toEqual([]);
  });

  it("HostScope sends every field the contract requires", () => {
    const fields = structFields(policyRs, "HostScope");
    expect(missingRequired(fields, "HostScope")).toEqual([]);
  });

  it("policy.check.command params are declared and complete", () => {
    // `check_command_allowing` delegates to `check_command_on`, which builds
    // the params for every lane; that is the function that sends them.
    const keys = paramKeys(block(policyRs, /pub\(crate\) fn check_command_on\(/));
    expect(keys).toEqual(expect.arrayContaining(["command", "root", "scope"]));
    expect(undeclared(keys, "CommandCheckParams")).toEqual([]);
    expect(missingRequired(keys, "CommandCheckParams")).toEqual([]);
  });

  it("policy.check.file params are declared and complete", () => {
    const keys = paramKeys(block(policyRs, /pub fn check_file\(/));
    expect(keys).toEqual(expect.arrayContaining(["root", "path", "op", "scope"]));
    expect(undeclared(keys, "FileCheckParams")).toEqual([]);
    expect(missingRequired(keys, "FileCheckParams")).toEqual([]);
  });

  it("hello params are declared and complete", () => {
    const call = /OP_HELLO,\s*Some\(serde_json::json!\(\{([^}]*)\}\)\)/.exec(sidecarRs);
    expect(call, "hello call not found").not.toBeNull();
    const keys = [...call![1].matchAll(/"(\w+)"\s*:/g)].map((m) => m[1]);
    expect(keys).toEqual(expect.arrayContaining(["protocol"]));
    expect(undeclared(keys, "HelloParams")).toEqual([]);
    expect(missingRequired(keys, "HelloParams")).toEqual([]);
  });

  it("HelloResult reads only fields Go sends", () => {
    const fields = structFields(protocolRs, "HelloResult");
    expect(fields).toEqual(expect.arrayContaining(["protocol", "ops", "posture"]));
    expect(undeclared(fields, "HelloResult")).toEqual([]);
  });

  it("HelloResult reads the per-op deadlines Manvi advertises, and only fields Go sends", () => {
    expect(structFields(protocolRs, "HelloResult")).toContain("op_limits");
    const limit = structFields(protocolRs, "OpLimit");
    expect(limit).toEqual(expect.arrayContaining(["lane", "deadline_ms"]));
    expect(undeclared(limit, "OpLimit")).toEqual([]);
  });

  it("the sidecar sizes its timeouts from the advertised deadlines and says when it falls back", () => {
    expect(sidecarRs).toMatch(/fn advertised_timeout\(/);
    expect(sidecarRs).toMatch(/Budget::PerOp => match advertised_timeout\(/);
    expect(sidecarRs).toMatch(/does not advertise op deadlines/);
  });
});

describe("repository reads are bound to a root the request names", () => {
  // Manvi refuses these with E_BAD_ROOT when the root is missing, so a host
  // that builds one of these requests must send it; the contract pins which.
  it.each([
    ["DevmapStatusParams", "root"],
    ["DevmapQueryParams", "root"],
    ["RefineParams", "repo_root"],
    ["GapScanParams", "repo_root"],
  ])("%s requires %s", (type, field) => {
    expect(contract.types[type].fields?.[field]?.required).toBe(true);
  });
});

describe("the ops GitPulse names are served", () => {
  const served = new Set([...contract.ops.always, ...contract.ops.optional]);

  it("every OP_* constant is a served op", () => {
    const names = [...protocolRs.matchAll(/pub const OP_\w+: &str = "([^"]+)";/g)].map((m) => m[1]);
    expect(names.length).toBeGreaterThan(0);
    expect(names.filter((name) => !served.has(name))).toEqual([]);
  });

  it("the profile worker allowlist names only served ops", () => {
    const allow = /matches!\(\s*op,([\s\S]*?)\)\s*\{\s*return Err\(HarnessError::Protocol\(\s*"unsupported profile worker operation"/.exec(sidecarRs);
    expect(allow, "profile worker allowlist not found").not.toBeNull();
    const ops = [...allow![1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
    expect(ops.filter((op) => !served.has(op))).toEqual([]);
    expect(ops).toHaveLength(17);
    expect(ops).toEqual(expect.arrayContaining(["work.verify.task", "work.verify.get", "work.scan.gaps", "work.scan.get", "work.scan.cancel", "work.enhancements.refine", "work.assist.complete", "work.tasks.suggest", "work.tasks.organize", "work.runs.managed.continue"]));
  });

  it("what GitPulse sends work.verify.task and work.verify.get is declared, and nothing required is missing", () => {
    const fnBody = (name: string) => {
      const at = gateRs.indexOf(`pub(crate) fn ${name}(`);
      expect(at, `${name} not found`).toBeGreaterThanOrEqual(0);
      const rest = gateRs.slice(at);
      return rest.slice(0, rest.search(/\n\}\n/));
    };
    const start = paramKeys(fnBody("start_params"));
    expect(undeclared(start, "VerifyTaskParams")).toEqual([]);
    expect(missingRequired(start, "VerifyTaskParams")).toEqual([]);
    const get = paramKeys(fnBody("get_params"));
    expect(undeclared(get, "VerifyGetParams")).toEqual([]);
    expect(missingRequired(get, "VerifyGetParams")).toEqual([]);
  });

  it("what GitPulse sends work.runs.managed.continue is declared, and the op it names is the served one", () => {
    const managedRs = read("src-tauri", "src", "workbench", "managed_run.rs");
    const at = managedRs.indexOf("pub(crate) fn continue_params(");
    expect(at, "continue_params not found").toBeGreaterThanOrEqual(0);
    const rest = managedRs.slice(at);
    const keys = paramKeys(rest.slice(0, rest.search(/\n\}\n/)));
    expect(keys).toEqual(expect.arrayContaining(["id", "request_id", "message"]));
    expect(undeclared(keys, "ManagedContinueParams")).toEqual([]);
    expect(missingRequired(keys, "ManagedContinueParams")).toEqual([]);
    const op = /pub\(crate\) const OP_CONTINUE: &str = "([^"]+)";/.exec(managedRs);
    expect(op).not.toBeNull();
    expect(contract.ops.optional).toContain(op![1]);
    // What GitPulse reads back is a subset of what Manvi answers.
    expect(declared("ManagedContinueResult")).toEqual(expect.arrayContaining(["state", "request_id", "turn", "max_turns", "idle_deadline"]));

    const prepAt = managedRs.indexOf("pub(crate) fn prepare_params(");
    expect(prepAt, "prepare_params not found").toBeGreaterThanOrEqual(0);
    const prepRest = managedRs.slice(prepAt);
    const prepKeys = paramKeys(prepRest.slice(0, prepRest.search(/\n\}\n/)));
    expect(prepKeys).toEqual(expect.arrayContaining(["id", "request_id", "expected_revision", "max_continuations"]));
    expect(undeclared(prepKeys, "ManagedPrepareParams")).toEqual([]);
    expect(missingRequired(prepKeys, "ManagedPrepareParams")).toEqual([]);
  });

  it("what GitPulse sends work.scan.* and work.enhancements.refine is declared, and the root is always sent", () => {
    const fnBody = (name: string) => {
      const at = proposalsRs.indexOf(`pub(crate) fn ${name}(`);
      expect(at, `${name} not found`).toBeGreaterThanOrEqual(0);
      const rest = proposalsRs.slice(at);
      return rest.slice(0, rest.search(/\n\}\n/));
    };
    const start = paramKeys(fnBody("scan_start_params"));
    expect(undeclared(start, "GapScanParams")).toEqual([]);
    expect(missingRequired(start, "GapScanParams")).toEqual([]);
    const ref = paramKeys(fnBody("scan_ref_params"));
    expect(undeclared(ref, "GapScanReadParams")).toEqual([]);
    expect(missingRequired(ref, "GapScanReadParams")).toEqual([]);
    // refine: id, request_id and expected_revision come from the generation request; the root is added by the host.
    expect(workbenchRs).toMatch(/params\["repo_root"\] = json!\(root\);\s*return self\.worker_call\("work\.enhancements\.refine"/);
    expect(declared("RefineParams")).toEqual(expect.arrayContaining(["id", "request_id", "expected_revision", "repo_root"]));
  });

  it("what GitPulse sends work.assist.complete is declared, and max_output_tokens is always sent", () => {
    const aiRs = read("src-tauri", "src", "ai", "mod.rs");
    expect(aiRs).toContain('pub const OP_ASSIST_COMPLETE: &str = "work.assist.complete";');
    expect(contract.ops.optional).toContain("work.assist.complete");
    // Both the capability call and the real call, from run_cloud.
    const body = aiRs.slice(aiRs.indexOf("fn run_manvi("));
    const sent = [...body.matchAll(/serde_json::json!\(\{([^}]*)\}\)/g)]
      .map((m) => [...m[1].matchAll(/"(\w+)":/g)].map((k) => k[1]))
      .filter((keys) => keys.includes("max_output_tokens"));
    expect(sent.length).toBeGreaterThanOrEqual(2);
    for (const keys of sent) {
      expect(undeclared(keys, "AssistCompleteParams")).toEqual([]);
      expect(missingRequired(keys, "AssistCompleteParams")).toEqual([]);
    }
    expect(declared("AssistCompleteParams")).toEqual(expect.arrayContaining(["system", "user", "max_output_tokens", "dry_run"]));
  });

  it("what GitPulse sends capability.probe, local.scan, chat.prepare, and chat.settle is declared and complete", () => {
    const aiRs = read("src-tauri", "src", "ai", "mod.rs");

    const probeKeys = paramKeys(block(aiRs, /fn fetch_probe\(/));
    expect(probeKeys).toEqual(expect.arrayContaining(["base_url", "model", "declared_context_window", "max_output_tokens", "timeout_ms"]));
    expect(undeclared(probeKeys, "ProbeParams")).toEqual([]);
    expect(missingRequired(probeKeys, "ProbeParams")).toEqual([]);

    const scanKeys = paramKeys(block(aiRs, /pub fn scan_local_servers\(/));
    expect(scanKeys).toEqual(expect.arrayContaining(["timeout_ms", "capabilities"]));
    expect(undeclared(scanKeys, "LocalScanParams")).toEqual([]);
    expect(missingRequired(scanKeys, "LocalScanParams")).toEqual([]);

    const prepareKeys = paramKeys(block(aiRs, /fn prepare\(/));
    expect(prepareKeys).toEqual(expect.arrayContaining(["session_id", "system", "messages", "context_window", "reserved_output", "observed_prompt_tokens"]));
    expect(undeclared(prepareKeys, "PrepareParams")).toEqual([]);
    expect(missingRequired(prepareKeys, "PrepareParams")).toEqual([]);

    const settleKeys = paramKeys(block(aiRs, /fn settle\(/));
    expect(settleKeys).toEqual(expect.arrayContaining(["content", "server_parsed_calls", "reasoning_out_of_band", "output_tokens", "max_tokens_applied", "finish_reason"]));
    expect(undeclared(settleKeys, "SettleParams")).toEqual([]);
    expect(missingRequired(settleKeys, "SettleParams")).toEqual([]);
  });

  it("what GitPulse sends work.tasks.suggest and work.tasks.organize is declared and complete", () => {
    const suggestRs = read("src-tauri", "src", "workbench", "suggest.rs");
    const suggestBody = block(suggestRs, /pub\(crate\) fn params\(/);
    const suggestKeys = [...suggestBody.matchAll(/out\.insert\("(\w+)"\.into\(\)/g)].map((m) => m[1]);
    expect(suggestKeys).toEqual(expect.arrayContaining(["request_id", "repository_id", "limit", "max_priority"]));
    expect(undeclared(suggestKeys, "SuggestParams")).toEqual([]);
    expect(missingRequired(suggestKeys, "SuggestParams")).toEqual([]);

    const organizeRs = read("src-tauri", "src", "workbench", "organize.rs");
    const organizeBody = block(organizeRs, /pub\(crate\) fn params\(/);
    const organizeKeys = [...organizeBody.matchAll(/out\.insert\("(\w+)"\.into\(\)/g)].map((m) => m[1]);
    expect(organizeKeys).toEqual(expect.arrayContaining(["request_id", "repository_id"]));
    expect(undeclared(organizeKeys, "OrganizeParams")).toEqual([]);
    expect(missingRequired(organizeKeys, "OrganizeParams")).toEqual([]);
  });

  it("what GitPulse sends work.runs.managed.activate, work.runs.managed.stop, and work.enhancements.generate is declared and complete", () => {
    const managedRs = read("src-tauri", "src", "workbench", "managed_run.rs");
    const activateMatch = /"work\.runs\.managed\.activate",\s*json!\(\{([^}]*)\}\)/.exec(managedRs);
    expect(activateMatch, "work.runs.managed.activate call not found").not.toBeNull();
    const activateKeys = [...activateMatch![1].matchAll(/"(\w+)"\s*:/g)].map((m) => m[1]);
    expect(activateKeys).toEqual(expect.arrayContaining(["id", "owner_id", "session_id", "process_id", "process_start"]));
    expect(undeclared(activateKeys, "ManagedActivateParams")).toEqual([]);
    expect(missingRequired(activateKeys, "ManagedActivateParams")).toEqual([]);

    const stopMatch = /"work\.runs\.managed\.stop",\s*json!\(\{([^}]*)\}\)/.exec(managedRs);
    expect(stopMatch, "work.runs.managed.stop call not found").not.toBeNull();
    const stopKeys = [...stopMatch![1].matchAll(/"(\w+)"\s*:/g)].map((m) => m[1]);
    expect(stopKeys).toEqual(expect.arrayContaining(["id"]));
    expect(undeclared(stopKeys, "ManagedStopParams")).toEqual([]);
    expect(missingRequired(stopKeys, "ManagedStopParams")).toEqual([]);

    const genBody = block(workbenchRs, /fn generation_input\(/);
    const genLiteral = /params:\s*json!\(\{([^}]*"expected_revision"[^}]*)\}\)/.exec(genBody);
    expect(genLiteral, "generation_input params literal not found").not.toBeNull();
    const genKeys = [...genLiteral![1].matchAll(/"(\w+)"\s*:/g)].map((m) => m[1]);
    expect(genKeys).toEqual(expect.arrayContaining(["id", "request_id", "expected_revision"]));
    expect(undeclared(genKeys, "EnhancementGenerateParams")).toEqual([]);
    expect(missingRequired(genKeys, "EnhancementGenerateParams")).toEqual([]);
  });

  it("Prepared decodes ManagedPrepared permissively without deny_unknown_fields and declares only contract fields", () => {
    const managedRs = read("src-tauri", "src", "workbench", "managed_run.rs");
    const structStart = managedRs.indexOf("struct Prepared {");
    expect(structStart).toBeGreaterThan(0);
    const header = managedRs.slice(Math.max(0, structStart - 120), structStart);
    expect(header).not.toContain("deny_unknown_fields");
    const body = block(managedRs, /struct Prepared \{/);
    const fields = [...body.matchAll(/^\s+(?:pub\s+)?(\w+):/gm)].map((m) => m[1]);
    expect(fields).toEqual(expect.arrayContaining(["protocol_version", "id", "owner_id", "session_id", "process_id", "phase", "harness_digest", "harness_recovery"]));
    expect(undeclared(fields, "ManagedPrepared")).toEqual([]);
  });

  it("the evidence type the completion gate reads is the one Manvi stores a verification under", () => {
    const type = /pub\(crate\) const EVIDENCE_TYPE: &str = "([^"]+)";/.exec(gateRs);
    expect(type).not.toBeNull();
    expect(contract.ops.optional).toContain(type![1]);
  });

  it("the profile worker ops are optional: a build without the module does not serve them", () => {
    for (const op of ["work.enhancements.generate", "work.runs.managed.prepare"]) {
      expect(contract.ops.optional).toContain(op);
      expect(contract.ops.always).not.toContain(op);
    }
  });
});

describe("every op the harness sends is a named, contract-checked constant", () => {
  const served = new Set([...contract.ops.always, ...contract.ops.optional]);

  it("sidecar calls in the harness name an OP_* constant, never an op literal", () => {
    // What `every OP_* constant is a served op` cannot see: a literal handed
    // straight to `call` is in no list, so the hosted `serve.status` and
    // `serve.stop_all` went out unchecked against the contract.
    const offenders: string[] = [];
    for (const [file, text] of harnessProduction()) {
      for (const op of literalOpCalls(text)) offenders.push(`${file}: ${op}`);
    }
    expect(offenders).toEqual([]);
  });

  it("no serve.* op is spelled as a literal outside protocol.rs", () => {
    // `HOSTED_OPS` lists the hosted server's ops; it is not a call argument.
    const offenders: string[] = [];
    for (const [file, text] of harnessProduction()) {
      if (file === "protocol.rs") continue;
      // `serve.sock` and `serve.log` are file names; only the contract's ops count.
      for (const m of text.matchAll(/"(serve\.[a-z_]+)"/g)) if (served.has(m[1])) offenders.push(`${file}: ${m[1]}`);
    }
    expect(offenders).toEqual([]);
  });

  it("the literal-op scan sees a literal in a call (it is not vacuous)", () => {
    expect(literalOpCalls('let raw = self.call("serve.stop_all", None, t)?;')).toEqual(["serve.stop_all"]);
    expect(literalOpCalls('call_in_slot(\n owner,\n "policy.check",\n None)')).toEqual(["policy.check"]);
    expect(literalOpCalls("sidecar::call_typed::<PrepareResult>(OP_CHAT_PREPARE, params, t)")).toEqual([]);
    expect(literalOpCalls("self.call(OP_SERVE_STATUS, None, t)")).toEqual([]);
    expect(literalOpCalls('self.call("not an op", None, t)')).toEqual([]);
  });

  it("the test-item stripper keeps the production code after a test module (it does not cut the file)", () => {
    const decl = [
      "fn before() {}",
      "#[cfg(all(test, unix))]",
      "mod concurrent_tests;",
      "",
      'fn after() { let _ = sidecar::call("work.runs.managed.stop", None, t); }',
    ].join("\n");
    expect(literalOpCalls(withoutTestItems(decl))).toEqual(["work.runs.managed.stop"]);
    const inline = [
      "#[cfg(test)]",
      "mod tests {",
      '    fn fake() { self.call("serve.stop_all", None, t); let brace = "}"; let c = \'}\'; /* } */ }',
      '    const RAW: &str = r#"} mod x {"#;',
      "}",
      "pub struct Kept { pub a: u8 }",
      'fn after() { self.call_in_slot(&self.slot, "serve.status", None, t); }',
    ].join("\n");
    const kept = withoutTestItems(inline);
    expect(kept).toContain("pub struct Kept");
    expect(literalOpCalls(kept)).toEqual(["serve.status"]);
    // A test-only function or statement inside production code goes too; its neighbours stay.
    const stmt = '#[cfg(test)]\nlet lent = sidecar::call("a.b", None);\nlet kept = self.call("c.d", None);\n';
    expect(literalOpCalls(withoutTestItems(stmt))).toEqual(["c.d"]);
    expect(withoutTestItems(inline).split("\n")).toHaveLength(inline.split("\n").length);
  });

  it("the stripper leaves the production items after the test modules of the real harness files", () => {
    const files = harnessProduction();
    // Items that follow a `#[cfg(test)] mod` in their file; the old cut-at-first-test-module dropped them.
    expect(files.get("mod.rs")).toMatch(/\npub(?:\(crate\))? fn guard_files\b/);
    expect(files.get("mod.rs")).not.toMatch(/guard_files_with_workers_for_bench/);
    expect(files.get("protocol.rs")).toMatch(/pub struct ScanResult\b/);
    expect(files.get("policy.rs")).toMatch(/pub fn check_file\(/);
    for (const [file, text] of files) expect(text, file).not.toMatch(/#\[cfg\((?:all\()?test\b/);
  });

  it("the serve ops the hosted lane sends are constants, served, and the shapes Rust reads are declared", () => {
    const ops = Object.fromEntries([...protocolRs.matchAll(/pub const (OP_\w+): &str = "([^"]+)";/g)].map((m) => [m[1], m[2]]));
    expect(ops.OP_SERVE_STATUS).toBe("serve.status");
    expect(ops.OP_SERVE_STOP_ALL).toBe("serve.stop_all");
    expect(served.has("serve.status") && served.has("serve.stop_all")).toBe(true);
    // What GitPulse sends with serve.stop_all.
    expect(declared("ServeStopAllParams")).toContain("wait_ms");
    expect(sidecarRs).toMatch(/OP_SERVE_STOP_ALL,\s*Some\(serde_json::json!\(\{"wait_ms":/);
    // What it reads back of serve.status ...
    const hostedRs = read("src-tauri", "src", "harness", "hosted.rs");
    const status = structFields(hostedRs, "ServeStatus");
    expect(status).toEqual(expect.arrayContaining(["protocol", "owner_id", "process_id", "controller", "jobs"]));
    expect(undeclared(status, "ServeStatusResult")).toEqual([]);
    const job = structFields(hostedRs, "ServeJob");
    expect(job).toEqual(expect.arrayContaining(["id", "phase"]));
    const jobFields = contract.types.ServeStatusResult.fields?.jobs.items?.fields ?? {};
    expect(job.filter((name) => !(name in jobFields))).toEqual([]);
    // ... and of serve.stop_all (the `pending` ids sidecar.rs decodes).
    expect(declared("ServeStopAllResult")).toContain("pending");
  });
});
