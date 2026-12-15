import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import CloneModal from "./CloneModal.svelte";

const cloneModalSource = readFileSync(new URL("./CloneModal.svelte", import.meta.url), "utf8");
const remoteRustSource = readFileSync(
  new URL("../../../src-tauri/src/commands/remote.rs", import.meta.url),
  "utf8",
);

describe("CloneModal post-clone trust confirmation", () => {
  it("renders the clone form when open", () => {
    const { body } = render(CloneModal, { props: { isOpen: true } });
    expect(body).toContain("Clone Git repository");
    expect(body).toContain("clone-url");
    expect(body).toContain("clone-dest");
  });

  it("inspects trust via cmd_repository_trust after cmd_clone_repo and only grants after explicit approval", () => {
    // handleClone must inspect trust after cmd_clone_repo and pause on pendingTrust when not fully trusted.
    const handleCloneStart = cloneModalSource.indexOf("async function handleClone()");
    const handleTrustStart = cloneModalSource.indexOf("async function handleTrustAndOpen()");
    const handleSkipStart = cloneModalSource.indexOf("async function handleOpenWithoutTrust()");

    expect(handleCloneStart).toBeGreaterThan(-1);
    expect(handleTrustStart).toBeGreaterThan(handleCloneStart);
    expect(handleSkipStart).toBeGreaterThan(handleTrustStart);

    const handleCloneBody = cloneModalSource.slice(handleCloneStart, handleTrustStart);
    const handleTrustBody = cloneModalSource.slice(handleTrustStart, handleSkipStart);
    const handleSkipBody = cloneModalSource.slice(handleSkipStart, cloneModalSource.indexOf("function requestClose()"));

    // Clone path inspects trust and NEVER auto-grants trust.
    expect(handleCloneBody).toContain('invoke<string>("cmd_clone_repo"');
    expect(handleCloneBody).toContain('invoke<TrustPreview>("cmd_repository_trust"');
    expect(handleCloneBody).toContain("if (preview && !isFullyTrusted(preview))");
    expect(handleCloneBody).not.toContain("cmd_grant_repository_trust");

    // Explicit approval button calls cmd_grant_repository_trust with expectedIdentity.
    expect(handleTrustBody).toContain('invoke("cmd_grant_repository_trust"');
    expect(handleTrustBody).toContain("expectedIdentity: preview.identity");
    expect(cloneModalSource).toContain('data-testid="clone-trust-prompt"');
    expect(cloneModalSource).toContain('data-testid="clone-confirm-trust-btn"');
    expect(cloneModalSource).toContain('data-testid="clone-skip-trust-btn"');

    // Declining trust opens the repo without calling cmd_grant_repository_trust.
    expect(handleSkipBody).toContain("repoStore.openRepo(clonedPath)");
    expect(handleSkipBody).not.toContain("cmd_grant_repository_trust");
  });

  it("keeps cmd_clone_repo in Rust free of any automatic repository trust grant", () => {
    const fnStart = remoteRustSource.indexOf("pub async fn cmd_clone_repo");
    const fnEnd = remoteRustSource.indexOf("pub async fn cmd_git_preflight");
    expect(fnStart).toBeGreaterThan(-1);
    expect(fnEnd).toBeGreaterThan(fnStart);
    const fnBody = remoteRustSource.slice(fnStart, fnEnd);
    expect(fnBody).not.toContain("trust");
    expect(fnBody).not.toContain("grant");
  });
});
