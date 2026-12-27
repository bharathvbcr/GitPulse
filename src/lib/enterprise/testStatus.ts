// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { EnterprisePolicyStatus } from "./types";

/** An unmanaged install, as Rust answers it, with the fields a test is about. */
export const policyStatus = (extra: Partial<EnterprisePolicyStatus> = {}): EnterprisePolicyStatus => ({
  state: "unmanaged",
  path: null,
  searched_paths: ["/etc/waylode/policy.json"],
  reason: null,
  updates_disabled: false,
  pinned_channel: null,
  custom_update_base_url: null,
  locked_settings: [],
  problems: [],
  floor: { trust_level: "none", org_id: null, min_posture: null, violations: [], error: null },
  ...extra,
});
