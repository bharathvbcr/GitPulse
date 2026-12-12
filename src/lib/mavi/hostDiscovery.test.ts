import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "..", "components", "mavi", "MaviNewThread.svelte"), "utf8");

describe("MaviNewThread unified host discovery", () => {
  it("consumes discoverRunnerHosts with source labels while keeping manual alias entry", () => {
    expect(source).toContain("discoverRunnerHosts");
    expect(source).toContain('list="mavi-ssh-hosts"');
    expect(source).toContain('data-testid="mavi-ssh-host-input"');
    expect(source).toContain('data-testid="mavi-discovered-hosts"');
    expect(source).toContain('data-testid="mavi-tailscale-note"');
    expect(source).toContain('"Runner"');
    expect(source).toContain('"SSH Config"');
    expect(source).toContain('"Tailscale · Online"');
  });
});
