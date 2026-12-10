import { beforeEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { diagnostics } from "../diagnostics/diagnostics";
import { INTERNAL_ERROR_COPY } from "../ui/formatError";
import { formatMaviError } from "./errors";

describe("formatMaviError", () => {
  beforeEach(() => {
    diagnostics.clear();
  });

  it("formats backend failures with structured headline, detail, and Diagnostics entry", () => {
    const err = formatMaviError("host", { verb: "reach", object: "the Mavi host" }, new Error("socket closed\nby peer"));
    expect(err.scope).toBe("host");
    expect(err.headline).toBe("Couldn't reach the Mavi host.");
    expect(err.detail).toBe("socket closed by peer");
    expect(err.retryable).toBe(true);
    expect(err.isInternalFault).toBe(false);
    expect(typeof err.occurredAt).toBe("number");

    const entries = get(diagnostics);
    expect(entries).toHaveLength(1);
    expect(entries[0]).toMatchObject({ source: "mavi", message: "socket closed\nby peer" });
  });

  it("replaces JavaScript runtime faults with INTERNAL_ERROR_COPY and logs once to Diagnostics", () => {
    const fault = new TypeError("Cannot read properties of undefined (reading 'invoke')");
    const err = formatMaviError("replay", { verb: "load", object: "this thread" }, fault);

    expect(err.scope).toBe("replay");
    expect(err.headline).toBe("Couldn't load this thread.");
    expect(err.detail).toBe(INTERNAL_ERROR_COPY);
    expect(err.retryable).toBe(true);
    expect(err.isInternalFault).toBe(true);

    const entries = get(diagnostics);
    expect(entries).toHaveLength(1);
    expect(entries[0]).toMatchObject({
      severity: "error",
      source: "mavi",
      message: "Cannot read properties of undefined (reading 'invoke')",
    });
  });

  it("defaults retryable to false for non-idempotent send scopes and allows explicit override", () => {
    const sendErr = formatMaviError("send", { verb: "send", object: "the message" }, "Agent ended");
    expect(sendErr.retryable).toBe(false);

    const diffErr = formatMaviError("diff", { verb: "read", object: "the diff" }, "git diff failed");
    expect(diffErr.retryable).toBe(true);

    const overrideErr = formatMaviError("action", { verb: "check", object: "status" }, "timeout", { retryable: true });
    expect(overrideErr.retryable).toBe(true);
  });
});
