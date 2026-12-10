import type { ReactNode } from "react";
import { Pressable, StyleSheet, Text, View } from "react-native";
import { useControlPlane } from "../state/ControlPlaneContext";
import {
  formatRelativeAge,
  getFreshnessBannerModel,
  getTicketExpiryState,
} from "../state/freshness";
import { useNowTick } from "../state/useNowTick";
import { colors, radii, spacing } from "../theme/tokens";
import { MONO_FONT_FAMILY } from "../ui";

export interface FreshnessBannerProps {
  /** Optional extra action rendered beside the Resync button (e.g. Pair / Devices on Inbox). */
  readonly rightAction?: ReactNode;
  /** Compact padding variant for edge-to-edge modal headers such as the PTY drawer. */
  readonly padded?: boolean;
}

/**
 * Shared connection-state and snapshot-freshness header mounted across all five mobile routes.
 * Keeps its own 1-second sync-age clock so parent screens without live countdowns do not re-render.
 */
export function FreshnessBanner({ rightAction, padded = false }: FreshnessBannerProps) {
  const { state, resyncNow } = useControlPlane();
  const nowMs = useNowTick(state.lastSyncedAtMs !== null, 1000);
  const model = getFreshnessBannerModel(state, nowMs);

  const statusColor =
    model.tone === "danger"
      ? colors.danger
      : model.tone === "warning"
        ? colors.warning
        : model.tone === "info"
          ? colors.info
          : colors.accent;

  return (
    <View style={[styles.wrap, padded && styles.wrapPadded]}>
      <View style={styles.topRow}>
        <View style={styles.statusCol}>
          <Text style={[styles.connStatus, { color: statusColor }]} numberOfLines={1}>
            {model.statusLabel}
          </Text>
          <Text style={styles.epochMeta} numberOfLines={1}>
            epoch {state.hostEpoch} · seq {state.lastSeq} · {model.syncLabel}
          </Text>
        </View>
        <View style={styles.actionsRow}>
          <Pressable
            style={[styles.resyncBtn, !model.canResync && styles.resyncBtnDisabled]}
            disabled={!model.canResync}
            onPress={() => {
              if (model.canResync) {
                resyncNow();
              }
            }}
            accessibilityRole="button"
            accessibilityState={{ disabled: !model.canResync }}
          >
            <Text style={[styles.resyncBtnText, !model.canResync && styles.resyncBtnTextDisabled]}>
              {state.resyncing ? "Resyncing…" : "Resync"}
            </Text>
          </Pressable>
          {rightAction}
        </View>
      </View>

      {model.showBanner && model.bannerTitle && model.bannerMessage && (
        <View
          style={[
            styles.alertBanner,
            model.tone === "danger"
              ? styles.alertDanger
              : model.tone === "warning"
                ? styles.alertWarning
                : styles.alertInfo,
          ]}
        >
          <Text
            style={[
              styles.alertTitle,
              model.tone === "danger"
                ? styles.alertTitleDanger
                : model.tone === "warning"
                  ? styles.alertTitleWarning
                  : styles.alertTitleInfo,
            ]}
          >
            {model.bannerTitle}
          </Text>
          <Text style={styles.alertMessage}>{model.bannerMessage}</Text>
        </View>
      )}
    </View>
  );
}

/**
 * Isolated leaf badge that ticks every second for a single approval ticket's expiry
 * without triggering re-renders on surrounding list screens.
 */
export function TicketExpiryBadge({ expiresAtSec }: { readonly expiresAtSec: number }) {
  const nowMs = useNowTick(true, 1000);
  const expiry = getTicketExpiryState(expiresAtSec, nowMs);

  return (
    <View style={[styles.expiryPill, expiry.expired ? styles.expiryPillExpired : styles.expiryPillActive]}>
      <Text
        style={[
          styles.expiryPillText,
          expiry.expired ? styles.expiryTextExpired : styles.expiryTextActive,
        ]}
      >
        {expiry.label}
      </Text>
    </View>
  );
}

/**
 * Isolated leaf text showing relative update age (`Updated 3m ago · Cached`) without forcing
 * parent list screens to tick.
 */
export function RelativeUpdateStamp({
  timestampMs,
  cached,
}: {
  readonly timestampMs: number;
  readonly cached: boolean;
}) {
  const nowMs = useNowTick(true, 10_000);
  const age = formatRelativeAge(timestampMs, nowMs);

  return (
    <Text style={styles.updateStamp}>
      Updated {age}
      {cached ? " · Cached" : ""}
    </Text>
  );
}

const styles = StyleSheet.create({
  wrap: {
    marginBottom: spacing.md,
  },
  wrapPadded: {
    paddingHorizontal: spacing.md,
    paddingTop: spacing.sm,
    paddingBottom: spacing.sm,
    marginBottom: 0,
    backgroundColor: colors.bg,
    borderBottomWidth: 1,
    borderBottomColor: colors.border,
  },
  topRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.sm,
  },
  statusCol: {
    flex: 1,
    minWidth: 0,
  },
  connStatus: {
    fontSize: 12,
    fontWeight: "800",
    letterSpacing: 0.2,
  },
  epochMeta: {
    fontSize: 11,
    fontFamily: MONO_FONT_FAMILY,
    color: colors.textDim,
    marginTop: 2,
  },
  actionsRow: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.sm,
    flexShrink: 0,
  },
  resyncBtn: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs + 2,
  },
  resyncBtnDisabled: {
    opacity: 0.4,
  },
  resyncBtnText: {
    color: colors.text,
    fontSize: 12,
    fontWeight: "700",
  },
  resyncBtnTextDisabled: {
    color: colors.textMuted,
  },
  alertBanner: {
    marginTop: spacing.sm,
    borderRadius: radii.md,
    borderWidth: 1,
    padding: spacing.md,
  },
  alertWarning: {
    backgroundColor: colors.warningBg,
    borderColor: colors.warning,
  },
  alertDanger: {
    backgroundColor: colors.dangerBg,
    borderColor: colors.danger,
  },
  alertInfo: {
    backgroundColor: colors.infoBg,
    borderColor: colors.info,
  },
  alertTitle: {
    fontSize: 13,
    fontWeight: "800",
  },
  alertTitleWarning: {
    color: colors.warning,
  },
  alertTitleDanger: {
    color: colors.danger,
  },
  alertTitleInfo: {
    color: colors.info,
  },
  alertMessage: {
    color: colors.textMuted,
    fontSize: 12,
    lineHeight: 17,
    marginTop: 3,
  },
  expiryPill: {
    borderRadius: radii.sm,
    borderWidth: 1,
    paddingHorizontal: 6,
    paddingVertical: 2,
  },
  expiryPillActive: {
    backgroundColor: colors.warningBg,
    borderColor: colors.warning,
  },
  expiryPillExpired: {
    backgroundColor: colors.dangerBg,
    borderColor: colors.danger,
  },
  expiryPillText: {
    fontFamily: MONO_FONT_FAMILY,
    fontSize: 11,
    fontWeight: "700",
  },
  expiryTextActive: {
    color: colors.warning,
  },
  expiryTextExpired: {
    color: colors.danger,
  },
  updateStamp: {
    color: colors.textDim,
    fontFamily: MONO_FONT_FAMILY,
    fontSize: 11,
    marginTop: spacing.xs + 2,
  },
});
