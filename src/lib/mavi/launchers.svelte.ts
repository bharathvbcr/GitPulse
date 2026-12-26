// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The custom launcher profiles that speak ACP, read once from the tools
 * config: the new-thread form offers them, and threads are named by them.
 */
import { listCustomLaunchers } from "../settings/platformOps";
import type { ProviderOption, LauncherName } from "./providers";

class AcpLaunchers {
  profiles = $state<readonly LauncherName[]>([]);
  loading = $state(false);
  /** Why the profiles could not be read. Never the same as "there are none". */
  error = $state<string | null>(null);
  #loaded = false;

  /** Reads the profiles; `refresh` reads them again. */
  async load(refresh = false): Promise<void> {
    if (this.loading || (this.#loaded && !refresh)) return;
    this.loading = true;
    try {
      const all = (await listCustomLaunchers()) ?? [];
      this.profiles = all.filter((p) => p.mode === "acp").map((p) => ({ id: p.id, label: p.label || p.id, binary: p.binary }));
      this.error = null;
      this.#loaded = true;
    } catch (error) {
      this.error = error instanceof Error ? error.message : String(error);
    } finally {
      this.loading = false;
    }
  }

  /** Every agent a Mavi thread can be started with here. */
  get options(): ProviderOption[] {
    return [
      { backend: "claude", launcherId: null, label: "Claude Code", available: true, reason: null },
      { backend: "codex", launcherId: null, label: "Codex", available: true, reason: null },
      ...this.profiles.map((p) => ({ backend: "acp" as const, launcherId: p.id, label: p.label, available: true, reason: null })),
    ];
  }
}

export const acpLaunchers = new AcpLaunchers();
