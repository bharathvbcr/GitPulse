import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import IntegrationsSettingsSection from "./IntegrationsSettingsSection.svelte";
import type { IntegrationProvider } from "../../forge/client";

const PROVIDERS: readonly IntegrationProvider[] = [
  "gitlab",
  "bitbucket",
  "linear",
  "jira",
  "trello",
];

describe("IntegrationsSettingsSection", () => {
  it.each(PROVIDERS)(
    "renders masked token input, status badge, and Save/Test/Remove controls for %s",
    (provider) => {
      const { body } = render(IntegrationsSettingsSection, {
        props: { provider, active: false },
      });
      expect(body).toContain(`data-testid="integration-card-${provider}"`);
      expect(body).toContain(`data-testid="integration-status-${provider}"`);
      expect(body).toContain(`data-testid="integration-token-${provider}"`);
      expect(body).toContain('type="password"');
      expect(body).toContain(`data-testid="integration-save-${provider}"`);
      expect(body).toContain(`data-testid="integration-test-${provider}"`);
      expect(body).toContain(`data-testid="integration-remove-${provider}"`);
    },
  );

  it("renders non-secret external-sources.json fields and consent toggles for issue trackers", () => {
    const jira = render(IntegrationsSettingsSection, { props: { provider: "jira", active: false } }).body;
    expect(jira).toContain('aria-label="Jira site base URL"');
    expect(jira).toContain('aria-label="Jira project key"');
    expect(jira).toContain("Consent to local Jira issue sync");

    const linear = render(IntegrationsSettingsSection, { props: { provider: "linear", active: false } }).body;
    expect(linear).toContain('aria-label="Linear team key"');
    expect(linear).toContain("Consent to local Linear issue sync");

    const trello = render(IntegrationsSettingsSection, { props: { provider: "trello", active: false } }).body;
    expect(trello).toContain('aria-label="Trello board ID"');
    expect(trello).toContain("Consent to local Trello board config");
  });
});
