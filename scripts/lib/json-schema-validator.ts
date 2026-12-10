/**
 * Lightweight Draft 2020-12 JSON Schema validator for Manvi's serve wire contract.
 *
 * Intentionally zero-dependency so contract tests run directly under Vitest,
 * Bun, or Node without installing external schema packages or invoking cargo.
 */

export interface JsonSchema {
  $schema?: string;
  $id?: string;
  $ref?: string;
  $defs?: Record<string, JsonSchema>;
  title?: string;
  description?: string;
  type?: string | string[];
  enum?: unknown[];
  const?: unknown;
  required?: string[];
  properties?: Record<string, JsonSchema>;
  additionalProperties?: boolean | JsonSchema;
  items?: JsonSchema;
  minimum?: number;
  maximum?: number;
  minLength?: number;
  maxLength?: number;
  oneOf?: JsonSchema[];
  anyOf?: JsonSchema[];
  allOf?: JsonSchema[];
  [key: string]: unknown;
}

export interface ValidateOptions {
  /**
   * When true, any object schema that declares `properties` and does not
   * explicitly set `additionalProperties: true` rejects undeclared keys.
   * Useful for validating outgoing client requests against the wire contract
   * so silent field drops (like `scope.allowed_commands`) are caught at test time.
   */
  strictObjects?: boolean;
}

function resolvePointer(root: JsonSchema, ref: string): JsonSchema {
  if (!ref.startsWith("#/")) {
    throw new Error(`Unsupported $ref (only local JSON Pointer supported): ${ref}`);
  }
  const parts = ref
    .slice(2)
    .split("/")
    .map((p) => p.replace(/~1/g, "/").replace(/~0/g, "~"));
  let cur: unknown = root;
  for (const part of parts) {
    if (cur === null || typeof cur !== "object" || !(part in (cur as Record<string, unknown>))) {
      throw new Error(`Unresolvable $ref: ${ref}`);
    }
    cur = (cur as Record<string, unknown>)[part];
  }
  return cur as JsonSchema;
}

function jsonTypeOf(value: unknown): string {
  if (value === null) return "null";
  if (Array.isArray(value)) return "array";
  const t = typeof value;
  if (t === "number") {
    return Number.isInteger(value) ? "integer" : "number";
  }
  return t;
}

function matchesType(value: unknown, expected: string): boolean {
  const actual = jsonTypeOf(value);
  if (expected === "number") {
    return actual === "number" || actual === "integer";
  }
  return actual === expected;
}

function deepEqual(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (typeof a !== typeof b || a === null || b === null) return false;
  if (Array.isArray(a) && Array.isArray(b)) {
    return a.length === b.length && a.every((item, i) => deepEqual(item, b[i]));
  }
  if (typeof a === "object" && typeof b === "object" && !Array.isArray(a) && !Array.isArray(b)) {
    const aKeys = Object.keys(a as Record<string, unknown>);
    const bKeys = Object.keys(b as Record<string, unknown>);
    return (
      aKeys.length === bKeys.length &&
      aKeys.every((k) => k in (b as Record<string, unknown>) && deepEqual((a as Record<string, unknown>)[k], (b as Record<string, unknown>)[k]))
    );
  }
  return false;
}

function validateNode(
  root: JsonSchema,
  schema: JsonSchema,
  value: unknown,
  path: string,
  options: ValidateOptions,
  errors: string[],
): void {
  if (schema.$ref) {
    const target = resolvePointer(root, schema.$ref);
    validateNode(root, target, value, path, options, errors);
    // In Draft 2020-12, sibling keywords alongside $ref are also evaluated.
  }

  if (schema.allOf) {
    for (const sub of schema.allOf) {
      validateNode(root, sub, value, path, options, errors);
    }
  }

  if (schema.anyOf) {
    const matched = schema.anyOf.some((sub) => {
      const subErrors: string[] = [];
      validateNode(root, sub, value, path, options, subErrors);
      return subErrors.length === 0;
    });
    if (!matched) {
      errors.push(`${path}: value did not match anyOf schemas`);
    }
  }

  if (schema.oneOf) {
    let matches = 0;
    for (const sub of schema.oneOf) {
      const subErrors: string[] = [];
      validateNode(root, sub, value, path, options, subErrors);
      if (subErrors.length === 0) matches++;
    }
    if (matches !== 1) {
      errors.push(`${path}: value matched ${matches} oneOf schemas (expected 1)`);
    }
  }

  if (schema.const !== undefined && !deepEqual(value, schema.const)) {
    errors.push(`${path}: expected const ${JSON.stringify(schema.const)}, got ${JSON.stringify(value)}`);
  }

  if (schema.enum && !schema.enum.some((allowed) => deepEqual(value, allowed))) {
    errors.push(`${path}: value ${JSON.stringify(value)} is not in enum ${JSON.stringify(schema.enum)}`);
  }

  if (schema.type !== undefined) {
    const allowed = Array.isArray(schema.type) ? schema.type : [schema.type];
    if (!allowed.some((t) => matchesType(value, t))) {
      errors.push(`${path}: expected type ${allowed.join("|")}, got ${jsonTypeOf(value)}`);
      return;
    }
  }

  if (typeof value === "string") {
    if (schema.minLength !== undefined && value.length < schema.minLength) {
      errors.push(`${path}: string length ${value.length} < minLength ${schema.minLength}`);
    }
    if (schema.maxLength !== undefined && value.length > schema.maxLength) {
      errors.push(`${path}: string length ${value.length} > maxLength ${schema.maxLength}`);
    }
  }

  if (typeof value === "number") {
    if (schema.minimum !== undefined && value < schema.minimum) {
      errors.push(`${path}: number ${value} < minimum ${schema.minimum}`);
    }
    if (schema.maximum !== undefined && value > schema.maximum) {
      errors.push(`${path}: number ${value} > maximum ${schema.maximum}`);
    }
  }

  if (Array.isArray(value) && schema.items) {
    for (let i = 0; i < value.length; i++) {
      validateNode(root, schema.items, value[i], `${path}[${i}]`, options, errors);
    }
  }

  if (value !== null && typeof value === "object" && !Array.isArray(value)) {
    const obj = value as Record<string, unknown>;
    if (schema.required) {
      for (const req of schema.required) {
        if (!(req in obj) || obj[req] === undefined) {
          errors.push(`${path}: missing required property "${req}"`);
        }
      }
    }

    const props = schema.properties ?? {};
    for (const [key, val] of Object.entries(obj)) {
      if (key in props) {
        validateNode(root, props[key], val, `${path}.${key}`, options, errors);
      } else if (schema.additionalProperties === false) {
        errors.push(`${path}: undeclared property "${key}" (additionalProperties is false)`);
      } else if (schema.additionalProperties && typeof schema.additionalProperties === "object") {
        validateNode(root, schema.additionalProperties, val, `${path}.${key}`, options, errors);
      } else if (options.strictObjects && schema.properties && schema.additionalProperties !== true) {
        errors.push(`${path}: undeclared property "${key}"`);
      }
    }
  }
}

export function validateSchema(
  root: JsonSchema,
  schema: JsonSchema,
  value: unknown,
  options: ValidateOptions = {},
): string[] {
  const errors: string[] = [];
  validateNode(root, schema, value, "$", options, errors);
  return errors;
}
