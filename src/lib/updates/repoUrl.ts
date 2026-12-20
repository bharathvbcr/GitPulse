// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { writable } from "svelte/store";

/**
 * Tiny shared constants/state extracted from `updateCheck.ts` so eager shell
 * modules (`App.svelte`, `menuStateStore.ts`, `crashReport.ts`) do not pull
 * the full release-checker module into the startup chunk.
 */
export const REPOSITORY_URL = "https://github.com/bharathvbcr/GitPulse";

/** True while an update check request is currently in flight. */
export const updateCheckInFlight = writable(false);
