import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import {
  clearPendingPrimaryDeepLink,
  queuePendingPrimaryDeepLink,
} from "../desktop/deepLinkPending";
import PrimaryDeepLinkModal from "./PrimaryDeepLinkModal.svelte";

const HERE = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(HERE, "PrimaryDeepLinkModal.svelte"), "utf8");

describe("PrimaryDeepLinkModal", () => {
  afterEach(() => {
    clearPendingPrimaryDeepLink();
  });

  it("renders nothing when no deep link is pending", () => {
    const { body } = render(PrimaryDeepLinkModal);
    expect(body).not.toContain('data-testid="primary-labs-grant-modal"');
    expect(body).not.toContain('data-testid="primary-referral-modal"');
  });

  it("renders offline Labs upgrade guidance with copy-token action and never leaks raw JWT", () => {
    const rawJwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ1aWQtMTIifQ.secretSigValue123";
    queuePendingPrimaryDeepLink({ kind: "labs_grant", token: rawJwt, scheme: "waylode" });
    const { body } = render(PrimaryDeepLinkModal);
    expect(body).toContain('data-testid="primary-labs-grant-modal"');
    expect(body).toContain("Cohort Grants Require Waylode Labs");
    expect(body).toContain('data-testid="primary-labs-grant-copy-btn"');
    expect(body).toContain('data-testid="primary-labs-grant-download-btn"');
    expect(body).not.toContain(rawJwt);
    expect(body).not.toContain("secretSigValue123");
  });

  it("renders local referral confirmation prompt displaying the validated code", () => {
    queuePendingPrimaryDeepLink({ kind: "referral", code: "WLD-7K9P-2M4X", scheme: "waylode" });
    const { body } = render(PrimaryDeepLinkModal);
    expect(body).toContain('data-testid="primary-referral-modal"');
    expect(body).toContain("WLD-7K9P-2M4X");
    expect(body).toContain('data-testid="primary-referral-confirm-btn"');
  });

  it("stays strictly offline and routes clipboard copy through the resilient clipboard seam", () => {
    expect(source).not.toContain("fetch(");
    expect(source).not.toContain("XMLHttpRequest");
    expect(source).not.toContain("navigator.clipboard");
    expect(source).not.toContain("localStorage");
    expect(source).not.toContain("sessionStorage");
    expect(source).toContain('from "../desktop/clipboard"');
  });
});
