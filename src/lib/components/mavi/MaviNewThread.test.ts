import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviNewThread from "./MaviNewThread.svelte";

const newThreadSource = readFileSync(new URL("./MaviNewThread.svelte", import.meta.url), "utf8");

describe("MaviNewThread backend probe and inline trust recovery", () => {
  it("renders the agent pill and composer without throwing on SSR", () => {
    const html = render(MaviNewThread, {
      props: {
        onStarted: () => {},
        prefill: "Explain how this repository is structured",
      },
    }).body;

    expect(html).toContain('data-testid="mavi-start-agent-pill"');
    expect(html).toContain("Claude Code");
    expect(html).toContain("Explain how this repository is structured");
  });

  it("probes cmd_mavi_backends on mount and falls back to the first installed backend", () => {
    expect(newThreadSource).toContain(".backends()");
    expect(newThreadSource).toContain("probedBackends = list;");
    expect(newThreadSource).toContain("list.find((b) => b.backend !== \"agy\" && b.installed)");
    expect(newThreadSource).toContain("ACP Launchers");
    expect(newThreadSource).toContain("Installed");
    expect(newThreadSource).toContain("Not installed");
    expect(newThreadSource).toContain("backend: agent");
    expect(newThreadSource).toContain('launcherId: agent === "acp" ? selectedLauncherId : undefined');
  });

  it("keeps SSH restricted to claude and switches to local for codex, acp, and agy", () => {
    expect(newThreadSource).toContain('if (nextBackend !== "claude") {\n      where = "local";\n      acknowledged = false;\n    }');
    expect(newThreadSource).toContain('disabled={agent !== "claude"}');
    expect(newThreadSource).toContain("SSH is supported only for Claude Code threads");
  });

  it("intercepts repository_trust_required via readIpcError and retries after requestRepositoryTrust", () => {
    expect(newThreadSource).toContain("const refusal = readIpcError(e);");
    expect(newThreadSource).toContain('if (refusal?.kind === "repository_trust_required")');
    expect(newThreadSource).toContain('data-testid="mavi-trust-banner"');
    expect(newThreadSource).toContain('data-testid="mavi-trust-repository"');
    expect(newThreadSource).toContain("Trust this repository");
    expect(newThreadSource).toContain(
      "This repository is not trusted for terminals and agents. Git and Waylode's read tools work here; starting a session in it needs your approval.",
    );
    expect(newThreadSource).toContain('requestRepositoryTrust(wanted, "Trust Repository", undefined, { offerExtension: false })');
    expect(newThreadSource).toContain("if (!approved) return;");
    expect(newThreadSource).toContain("await start();");
  });
});
