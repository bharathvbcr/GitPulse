import { writable, get } from "svelte/store";
import {
  dismissReferralClaim,
  getReferralStatus,
  submitReferralClaim,
  validateReferralCodeInput,
  type DeepLinkRouteSummary,
  type ReferralClaimResult,
  type ReferralStatus,
} from "./client";
import { isTauri } from "../platform";
import { formatError } from "../ui/formatError";

export type ReferralDialogSource = "deep-link" | "manual";

export interface ReferralStoreState {
  open: boolean;
  code: string;
  source: ReferralDialogSource;
  status: ReferralStatus | null;
  loadingStatus: boolean;
  submitting: boolean;
  error: string | null;
  lastResult: ReferralClaimResult | null;
}

const INITIAL_STATE: ReferralStoreState = {
  open: false,
  code: "",
  source: "deep-link",
  status: null,
  loadingStatus: false,
  submitting: false,
  error: null,
  lastResult: null,
};

function createReferralStore() {
  const store = writable<ReferralStoreState>({ ...INITIAL_STATE });

  async function refreshStatus(): Promise<ReferralStatus | null> {
    if (!isTauri()) return get(store).status;
    store.update((s) => ({ ...s, loadingStatus: true }));
    try {
      const status = await getReferralStatus();
      store.update((s) => ({ ...s, status, loadingStatus: false }));
      return status;
    } catch {
      store.update((s) => ({ ...s, loadingStatus: false }));
      return null;
    }
  }

  async function handleDeepLink(summary: DeepLinkRouteSummary): Promise<void> {
    if (summary.kind !== "referral" || !summary.referral_code) return;
    const code = summary.referral_code.trim();
    const status = (await refreshStatus()) ?? get(store).status;
    if (status?.dismissed_permanently) return;
    const alreadyClaimed = status?.claimed.some(
      (record) => record.code.toLowerCase() === code.toLowerCase(),
    );
    if (alreadyClaimed) return;
    store.update((s) => ({
      ...s,
      open: true,
      code,
      source: "deep-link",
      error: null,
      lastResult: null,
    }));
  }

  function openDialog(code: string, source: ReferralDialogSource = "manual"): void {
    const trimmed = code.trim();
    store.update((s) => ({
      ...s,
      open: true,
      code: trimmed,
      source,
      error: null,
      lastResult: null,
    }));
    void refreshStatus();
  }

  function closeDialog(): void {
    store.update((s) => ({
      ...s,
      open: false,
      error: null,
      submitting: false,
    }));
  }

  async function confirmClaim(overrideCode?: string): Promise<ReferralClaimResult | null> {
    const current = get(store);
    const code = (overrideCode ?? current.code).trim();
    const validationError = validateReferralCodeInput(code);
    if (validationError) {
      store.update((s) => ({ ...s, error: validationError }));
      return null;
    }
    if (current.submitting) return null;
    store.update((s) => ({ ...s, submitting: true, error: null }));
    try {
      const result = await submitReferralClaim(code);
      const nextStatus = await refreshStatus();
      store.update((s) => ({
        ...s,
        submitting: false,
        lastResult: result,
        status: nextStatus ?? s.status,
      }));
      return result;
    } catch (err) {
      store.update((s) => ({
        ...s,
        submitting: false,
        error: formatError(err),
      }));
      return null;
    }
  }

  async function dismiss(code?: string | null, permanent = false): Promise<void> {
    const current = get(store);
    const targetCode = code === undefined ? current.code || null : code;
    store.update((s) => ({
      ...s,
      open: false,
      error: null,
      submitting: false,
      lastResult: null,
    }));
    if (!isTauri()) return;
    try {
      const nextStatus = await dismissReferralClaim(targetCode, permanent);
      store.update((s) => ({ ...s, status: nextStatus }));
    } catch {
      // Dismissing never blocks the user or emits network traffic.
    }
  }

  function reset(): void {
    store.set({ ...INITIAL_STATE });
  }

  return {
    subscribe: store.subscribe,
    refreshStatus,
    handleDeepLink,
    openDialog,
    closeDialog,
    confirmClaim,
    dismiss,
    reset,
  };
}

export const referralStore = createReferralStore();
