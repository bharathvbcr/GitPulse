import { invoke } from "@tauri-apps/api/core";
import type { LocalDeliveryReport } from "./types";

export async function fetchLocalDeliveryReport(
  repoPath: string,
  windowDays: number,
): Promise<LocalDeliveryReport> {
  return invoke<LocalDeliveryReport>("cmd_delivery_analytics", {
    repoPath,
    windowDays,
  });
}

export function formatHours(hours: number | null | undefined): string {
  if (hours == null || !Number.isFinite(hours)) return "—";
  if (hours < 1) {
    const mins = Math.round(hours * 60);
    return `${mins}m`;
  }
  if (hours < 48) {
    return `${hours.toFixed(1)}h`;
  }
  const days = hours / 24;
  return `${days.toFixed(1)}d`;
}

export function formatPercent(ratio: number | null | undefined): string {
  if (ratio == null || !Number.isFinite(ratio)) return "—";
  return `${Math.round(ratio * 100)}%`;
}

export function formatUsd(usd: number | null | undefined): string {
  if (usd == null || !Number.isFinite(usd)) return "—";
  if (usd === 0) return "$0.00";
  if (usd < 0.01) return `$${usd.toFixed(4)}`;
  return `$${usd.toFixed(2)}`;
}
