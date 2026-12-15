import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import CheckList from "./CheckList.svelte";
import type { CheckItem } from "../../github/types";

describe("CheckList", () => {
  it("renders categorized checks and only exposes clickable log links for https:// URLs", () => {
    const checks: CheckItem[] = [
      {
        name: "rust-tests",
        bucket: "failure",
        state: "FAILURE",
        workflow: "CI",
        details_url: "https://github.com/bharathvbcr/GitPulse/actions/runs/1/job/2",
      },
      {
        name: "unsafe-http",
        bucket: "failure",
        state: "ERROR",
        details_url: "http://insecure.example.com/log",
      },
      {
        name: "unsafe-js",
        bucket: "pending",
        state: "IN_PROGRESS",
        details_url: "javascript:alert(1)",
      },
      {
        name: "lint",
        bucket: "success",
        state: "SUCCESS",
        details_url: "https://github.com/bharathvbcr/GitPulse/actions/runs/1/job/3",
      },
    ];

    const { body } = render(CheckList, { props: { checks } });
    expect(body).toContain("Failing (2)");
    expect(body).toContain("Pending (1)");
    expect(body).toContain("Passing (1)");
    expect(body).toContain("rust-tests");
    expect(body).toContain('data-check-log-link="https://github.com/bharathvbcr/GitPulse/actions/runs/1/job/2"');
    expect(body).toContain('data-check-log-link="https://github.com/bharathvbcr/GitPulse/actions/runs/1/job/3"');
    expect(body).not.toContain("http://insecure.example.com/log");
    expect(body).not.toContain("javascript:alert(1)");
  });
});
