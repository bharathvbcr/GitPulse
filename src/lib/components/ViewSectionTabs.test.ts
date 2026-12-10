import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { compile } from "svelte/compiler";
import ViewSectionTabs from "./ViewSectionTabs.svelte";

const source = readFileSync(new URL("./ViewSectionTabs.svelte", import.meta.url), "utf8");

describe("ViewSectionTabs", () => {
  const attention = {
    conflictedCount: 0,
    verdictStatus: null,
    maviNeedsYou: 0,
    maviFailed: 0,
  };

  it("keeps active and inactive section labels visible down to 900px and provides a labeled More menu below 900px", () => {
    const { body } = render(ViewSectionTabs, {
      props: { view: "work", attention },
    });
    expect(body).toContain(">Overview<");
    expect(body).toContain(">Remote<");
    expect(body).toContain(">Repo Tasks<");
    expect(body).toContain('data-testid="section-more-trigger"');
    expect(body).toContain(">More<");
    expect(source).toContain("@min-[900px]:inline-flex");
    expect(source).toContain("@min-[900px]:hidden");
    expect(source).not.toContain("@min-[1100px]:inline");
  });

  it("has no accessibility compiler warnings", () => {
    const { warnings } = compile(source, { generate: "client" });
    expect(warnings.filter(({ code }) => code.startsWith("a11y_"))).toEqual([]);
  });
});
