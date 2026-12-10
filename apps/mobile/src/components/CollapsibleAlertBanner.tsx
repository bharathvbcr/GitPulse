import { useEffect, useState } from "react";
import { Pressable, StyleSheet, Text, View } from "react-native";
import type { BannerAlert } from "../protocol/types";
import { colors, radii, spacing } from "../theme/tokens";

function getSeverityStyle(severity: BannerAlert["severity"]) {
  if (severity === "error") return styles.bannerError;
  if (severity === "warning") return styles.bannerWarn;
  return styles.bannerInfo;
}

function getHighestSeverity(banners: readonly BannerAlert[]): BannerAlert["severity"] {
  if (banners.some((b) => b.severity === "error")) return "error";
  if (banners.some((b) => b.severity === "warning")) return "warning";
  return "info";
}

/**
 * Renders control-plane alert banners without crowding the mobile Inbox.
 * When multiple alerts are queued, collapses them into a single expandable row
 * styled by the highest active severity.
 */
export function CollapsibleAlertBanner({
  banners,
  onDismiss,
}: {
  banners: readonly BannerAlert[];
  onDismiss: (bannerId: string) => void;
}) {
  const [expanded, setExpanded] = useState(false);

  useEffect(() => {
    if (banners.length <= 1 && expanded) {
      setExpanded(false);
    }
  }, [banners.length, expanded]);

  if (banners.length === 0) {
    return null;
  }

  if (banners.length === 1) {
    const banner = banners[0];
    return (
      <View style={[styles.banner, getSeverityStyle(banner.severity)]}>
        <View style={styles.bannerHeader}>
          <Text style={styles.bannerTitle} numberOfLines={1}>
            {banner.title}
          </Text>
          <Pressable
            onPress={() => onDismiss(banner.id)}
            accessibilityRole="button"
            accessibilityLabel={`Dismiss ${banner.title}`}
          >
            <Text style={styles.dismiss}>Dismiss</Text>
          </Pressable>
        </View>
        <Text style={styles.bannerMsg}>{banner.message}</Text>
      </View>
    );
  }

  const latest = banners[0];
  const severity = getHighestSeverity(banners);
  const extraCount = banners.length - 1;

  return (
    <View style={[styles.banner, getSeverityStyle(severity)]}>
      <Pressable
        style={styles.summaryRow}
        onPress={() => setExpanded((prev) => !prev)}
        accessibilityRole="button"
        accessibilityState={{ expanded }}
        accessibilityLabel={`${banners.length} alerts. ${expanded ? "Collapse" : "Expand"} alert list`}
      >
        <View style={styles.summaryTextWrap}>
          <Text style={styles.bannerTitle} numberOfLines={1}>
            {latest.title}
          </Text>
          <Text style={styles.countBadge}>+{extraCount} more</Text>
        </View>
        <Text style={styles.toggleText}>
          {expanded ? "Hide ▾" : `Show all (${banners.length}) ▸`}
        </Text>
      </Pressable>

      {expanded && (
        <View style={styles.expandedList}>
          {banners.map((banner) => (
            <View key={banner.id} style={styles.expandedItem}>
              <View style={styles.bannerHeader}>
                <Text style={styles.itemTitle} numberOfLines={1}>
                  {banner.title}
                </Text>
                <Pressable
                  onPress={() => onDismiss(banner.id)}
                  accessibilityRole="button"
                  accessibilityLabel={`Dismiss ${banner.title}`}
                >
                  <Text style={styles.dismiss}>Dismiss</Text>
                </Pressable>
              </View>
              <Text style={styles.bannerMsg}>{banner.message}</Text>
            </View>
          ))}
        </View>
      )}
    </View>
  );
}

const styles = StyleSheet.create({
  banner: {
    borderRadius: radii.md,
    borderWidth: 1,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm + 2,
    marginBottom: spacing.sm,
  },
  bannerWarn: { backgroundColor: colors.warningBg, borderColor: colors.warning },
  bannerError: { backgroundColor: colors.dangerBg, borderColor: colors.danger },
  bannerInfo: { backgroundColor: colors.infoBg, borderColor: colors.info },
  bannerHeader: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.sm,
    marginBottom: 4,
  },
  bannerTitle: {
    color: colors.text,
    fontWeight: "800",
    fontSize: 13,
    flexShrink: 1,
  },
  itemTitle: {
    color: colors.text,
    fontWeight: "700",
    fontSize: 12,
    flexShrink: 1,
  },
  dismiss: { color: colors.textMuted, fontSize: 12, fontWeight: "600" },
  bannerMsg: { color: colors.text, fontSize: 12, lineHeight: 17 },
  summaryRow: {
    flexDirection: "row",
    justifyContent: "space-between",
    alignItems: "center",
    gap: spacing.sm,
  },
  summaryTextWrap: {
    flexDirection: "row",
    alignItems: "center",
    gap: spacing.xs + 2,
    flex: 1,
    minWidth: 0,
  },
  countBadge: {
    color: colors.text,
    fontSize: 11,
    fontWeight: "700",
    backgroundColor: "rgba(255, 255, 255, 0.12)",
    paddingHorizontal: 6,
    paddingVertical: 1,
    borderRadius: radii.pill,
    overflow: "hidden",
  },
  toggleText: {
    color: colors.text,
    fontSize: 12,
    fontWeight: "700",
  },
  expandedList: {
    marginTop: spacing.sm,
    paddingTop: spacing.sm,
    borderTopWidth: 1,
    borderTopColor: "rgba(255, 255, 255, 0.14)",
    gap: spacing.sm,
  },
  expandedItem: {
    paddingBottom: spacing.xs,
  },
});
