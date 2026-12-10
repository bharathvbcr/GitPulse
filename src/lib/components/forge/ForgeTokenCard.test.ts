import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import ForgeTokenCard from "./ForgeTokenCard.svelte";
import type { ForgeRepoRef, ForgeTokenStatus } from "../../forge/client";

const gitlabRepo: ForgeRepoRef = {
  kind: "git_lab",
  host: "gitlab.com",
  owner: "acme/core",
  name: "app",
  full_path: "acme/core/app",
};

const bitbucketRepo: ForgeRepoRef = {
  kind: "bitbucket",
  host: "bitbucket.org",
  owner: "acme",
  name: "app",
  full_path: "acme/app",
};

describe("ForgeTokenCard", () => {
  it("renders GitLab token setup card with scope guidance and auth error", () => {
    const status: ForgeTokenStatus = {
      configured: false,
      source: "none",
      keychain_supported: true,
      env_var_hint: "GITLAB_TOKEN",
    };
    const { body } = render(ForgeTokenCard, {
      props: {
        forge: gitlabRepo,
        status,
        authError: "GitLab HTTP 401: Unauthorized",
        onSaved: () => {},
      },
    });
    expect(body).toContain('data-testid="forge-token-card"');
    expect(body).toContain("GitLab personal access token (gitlab.com)");
    expect(body).toContain("Recommended scope: api");
    expect(body).toContain("GitLab HTTP 401: Unauthorized");
    expect(body).toContain('type="password"');
    expect(body).toContain("Save to Keychain");
  });

  it("renders Bitbucket app password guidance and env-var fallback when keychain is unsupported", () => {
    const status: ForgeTokenStatus = {
      configured: false,
      source: "none",
      keychain_supported: false,
      env_var_hint: "BITBUCKET_TOKEN",
    };
    const { body } = render(ForgeTokenCard, {
      props: {
        forge: bitbucketRepo,
        status,
        onSaved: () => {},
      },
    });
    expect(body).toContain("Bitbucket access token or username:app_password (bitbucket.org)");
    expect(body).toContain('data-testid="forge-keychain-fallback"');
    expect(body).toContain("BITBUCKET_TOKEN");
    expect(body).toContain("pullrequests:write");
  });

  it("shows remove button and Keychain badge when a keychain token is already stored", () => {
    const status: ForgeTokenStatus = {
      configured: true,
      source: "keychain",
      keychain_supported: true,
      env_var_hint: "GITLAB_TOKEN",
    };
    const { body } = render(ForgeTokenCard, {
      props: {
        forge: gitlabRepo,
        status,
        onSaved: () => {},
      },
    });
    expect(body).toContain('data-testid="forge-token-source"');
    expect(body).toContain("Keychain");
    expect(body).toContain('data-testid="forge-token-delete-btn"');
  });
});
