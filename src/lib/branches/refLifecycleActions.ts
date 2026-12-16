import { repoStore, type MutationTarget } from "../stores/repoStore";
import { askConfirm, askSelect, askText } from "../stores/modalStore";
import { toastStore } from "../stores/toastStore";
import { describeError } from "../ui/copy/describeFailure";
import { reportFailure } from "../stores/mutationOutcome";
import type { BranchInfo, TagInfo } from "./types";

async function pickRemote(
  title: string,
  message: string,
  confirmLabel: string,
  destructive = false,
): Promise<string | null> {
  let remotes: { name: string; fetch_url: string | null }[];
  try {
    const list = await repoStore.listRemotes();
    remotes = list.remotes;
  } catch (err) {
    toastStore.error(`Couldn't list remotes: ${describeError(err, "repo")}`);
    return null;
  }
  if (remotes.length === 0) {
    toastStore.error("No remotes are configured for this repository.");
    return null;
  }
  if (remotes.length === 1) {
    return remotes[0]!.name;
  }
  return askSelect({
    title,
    message,
    options: remotes.map((r) => ({
      value: r.name,
      label: r.name,
      detail: r.fetch_url || undefined,
    })),
    initialValue: remotes.find((r) => r.name === "origin")?.name ?? remotes[0]!.name,
    confirmLabel,
    destructive,
  });
}

export async function pushTagAction(
  tag: TagInfo,
  target: MutationTarget | null = repoStore.captureTarget(),
) {
  const remote = await pickRemote(
    "Push tag",
    `Choose the remote to push tag "${tag.name}" to:`,
    "Push tag",
  );
  if (!remote) return;
  const outcome = await repoStore.pushTag(remote, tag.name, target);
  if (!reportFailure(outcome, "Couldn't push the tag")) return;
  toastStore.success(`Pushed tag "${tag.name}" to ${remote}`);
}

export async function deleteRemoteTagAction(
  tag: TagInfo,
  target: MutationTarget | null = repoStore.captureTarget(),
) {
  const remote = await pickRemote(
    "Delete remote tag",
    `Choose the remote to delete tag "${tag.name}" from:`,
    "Continue",
    true,
  );
  if (!remote) return;
  const ok = await askConfirm({
    title: "Delete remote tag",
    message: `Delete tag "${tag.name}" from remote "${remote}"? This removes refs/tags/${tag.name} on the remote.`,
    confirmLabel: "Delete remote tag",
    destructive: true,
  });
  if (!ok) return;
  const outcome = await repoStore.deleteRemoteTag(remote, tag.name, target);
  if (!reportFailure(outcome, "Couldn't delete the remote tag")) return;
  toastStore.success(`Deleted tag "${tag.name}" from ${remote}`);
}

export async function deleteRemoteBranchAction(
  branch: BranchInfo,
  target: MutationTarget | null = repoStore.captureTarget(),
) {
  const remote = branch.remote_name || branch.name.split("/")[0] || "";
  const shortName =
    remote && branch.name.startsWith(`${remote}/`)
      ? branch.name.slice(remote.length + 1)
      : branch.name;
  if (!remote || !shortName) {
    toastStore.error("Couldn't determine the remote and branch name.");
    return;
  }
  const ok = await askConfirm({
    title: "Delete remote branch",
    message: `Delete branch "${shortName}" from remote "${remote}"? This removes refs/heads/${shortName} on the remote.`,
    confirmLabel: "Delete remote branch",
    destructive: true,
  });
  if (!ok) return;
  const outcome = await repoStore.deleteRemoteBranch(remote, shortName, target);
  if (!reportFailure(outcome, "Couldn't delete the remote branch")) return;
  toastStore.success(`Deleted remote branch "${remote}/${shortName}"`);
}

export async function setUpstreamAction(
  branch: BranchInfo,
  remoteBranches: BranchInfo[],
  target: MutationTarget | null = repoStore.captureTarget(),
) {
  let chosen: string | null;
  if (remoteBranches.length > 0) {
    const preferred =
      branch.upstream ||
      remoteBranches.find((r) => r.name === `origin/${branch.name}`)?.name ||
      remoteBranches[0]!.name;
    chosen = await askSelect({
      title: "Set upstream",
      message: `Select the remote-tracking branch for "${branch.name}":`,
      options: remoteBranches.map((r) => ({
        value: r.name,
        label: r.name,
      })),
      initialValue: preferred,
      confirmLabel: "Set upstream",
    });
  } else {
    chosen = await askText({
      title: "Set upstream",
      message: `Enter the remote-tracking branch for "${branch.name}":`,
      placeholder: `origin/${branch.name}`,
      initialValue: branch.upstream ?? `origin/${branch.name}`,
      confirmLabel: "Set upstream",
    });
  }
  const trimmed = chosen?.trim();
  if (!trimmed) return;
  const outcome = await repoStore.setUpstream(branch.name, trimmed, target);
  if (!reportFailure(outcome, "Couldn't set the upstream branch")) return;
  toastStore.success(`Set upstream for "${branch.name}" to ${trimmed}`);
}

export async function unsetUpstreamAction(
  branch: BranchInfo,
  target: MutationTarget | null = repoStore.captureTarget(),
) {
  const outcome = await repoStore.unsetUpstream(branch.name, target);
  if (!reportFailure(outcome, "Couldn't unset the upstream branch")) return;
  toastStore.success(`Unset upstream for "${branch.name}"`);
}
