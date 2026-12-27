// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import type { IntegrationProvider } from "../../forge/client";
import IntegrationsSettingsSection from "./IntegrationsSettingsSection.svelte";

const body = (provider: IntegrationProvider) => render(IntegrationsSettingsSection, { props: { provider } }).body;

const source = readFileSync("src/lib/components/settings/IntegrationsSettingsSection.svelte", "utf8");

describe("IntegrationsSettingsSection", () => {
  it.each(["gitlab", "bitbucket", "linear", "jira"] as const)(
    "offers a masked token field and no action before %s's status is known",
    (provider) => {
      const html = body(provider);
      const field = html.match(/<input[^>]*type="password"[^>]*>/)?.[0] ?? "";
      expect(field).toContain(`data-testid="integration-token-${provider}"`);
      expect(field).toContain('autocomplete="off"');
      expect(html).toContain("Unknown");
      expect(html.match(/<button[^>]*>/g)?.every((button) => button.includes("disabled"))).toBe(true);
    },
  );

  it("asks for an address only where a token belongs to one", () => {
    expect(body("gitlab")).toContain('aria-label="GitLab host"');
    expect(body("jira")).toContain('aria-label="Jira site URL"');
    expect(body("linear")).not.toContain('type="text"');
    expect(body("bitbucket")).not.toContain('type="text"');
  });

  it("empties the field only once the token is saved", () => {
    expect(source).toMatch(/if \(await write\(\(\) => saveIntegrationToken\(provider, site, token\.trim\(\)\)\)\) token = "";/);
  });

  it("drops an answer about the site named before, and asks again when the field is left", () => {
    expect(source).toMatch(/function siteEdited\(value: string\) \{\s*typedSite = value;\s*latest \+= 1;\s*busy = false;\s*status = null;/);
    expect(source).toMatch(/onblur=\{\(\) => \{[^}]*if \(status === null && !busy && error === null\) void refresh\(\);/);
  });

  it("holds the site still while a save or removal runs", () => {
    expect(source).toMatch(/disabled=\{writing\}\s*oninput=\{\(event\) => siteEdited/);
    expect(source).toContain("void write(() => deleteIntegrationToken(provider, site))");
  });
});
