import type { ReactNode } from "react";
import {
  KeyboardAvoidingView,
  Platform,
  ScrollView,
  StyleSheet,
  View,
  type StyleProp,
  type ViewStyle,
} from "react-native";
import { useSafeAreaInsets } from "react-native-safe-area-context";
import { colors, spacing } from "../theme/tokens";

export type SafeAreaEdge = "top" | "bottom" | "left" | "right";

export interface ScreenLayoutProps {
  readonly children: ReactNode;
  /** Render a scrollable container (`true`, default) or a full-viewport `flex: 1` container (`false`). */
  readonly scroll?: boolean;
  /** Wrap content in `KeyboardAvoidingView` (`true`, default). */
  readonly keyboardAvoiding?: boolean;
  /** Additional keyboard offset on iOS to account for the native Stack header. */
  readonly keyboardVerticalOffset?: number;
  /** Safe-area edges to pad. Defaults to `["bottom", "left", "right"]` (Stack header handles top). */
  readonly edges?: readonly SafeAreaEdge[];
  /** Apply default screen horizontal/vertical padding when `scroll` is true (default `true`). */
  readonly padded?: boolean;
  readonly style?: StyleProp<ViewStyle>;
  readonly contentContainerStyle?: StyleProp<ViewStyle>;
}

const DEFAULT_EDGES: readonly SafeAreaEdge[] = ["bottom", "left", "right"];

/**
 * Shared mobile screen container enforcing safe-area insets, `KeyboardAvoidingView`,
 * and `keyboardShouldPersistTaps="handled"` across all routes.
 */
export function ScreenLayout({
  children,
  scroll = true,
  keyboardAvoiding = true,
  keyboardVerticalOffset = Platform.OS === "ios" ? 88 : 0,
  edges = DEFAULT_EDGES,
  padded = true,
  style,
  contentContainerStyle,
}: ScreenLayoutProps) {
  const insets = useSafeAreaInsets();
  const hasTop = edges.includes("top");
  const hasBottom = edges.includes("bottom");
  const hasLeft = edges.includes("left");
  const hasRight = edges.includes("right");

  const edgePadding: ViewStyle = {
    paddingTop: hasTop ? insets.top : 0,
    paddingLeft: hasLeft ? insets.left : 0,
    paddingRight: hasRight ? insets.right : 0,
    paddingBottom: hasBottom ? insets.bottom : 0,
  };

  const scrollContentPadding: ViewStyle = {
    paddingTop: (hasTop ? insets.top : 0) + (padded ? spacing.lg : 0),
    paddingLeft: (hasLeft ? insets.left : 0) + (padded ? spacing.lg : 0),
    paddingRight: (hasRight ? insets.right : 0) + (padded ? spacing.lg : 0),
    paddingBottom: (hasBottom ? insets.bottom : 0) + (padded ? spacing.xl : 0),
  };

  const body = scroll ? (
    <ScrollView
      style={[styles.fill, style]}
      contentContainerStyle={[scrollContentPadding, contentContainerStyle]}
      keyboardShouldPersistTaps="handled"
      contentInsetAdjustmentBehavior="automatic"
    >
      {children}
    </ScrollView>
  ) : (
    <View style={[styles.fill, edgePadding, style, contentContainerStyle]}>
      {children}
    </View>
  );

  if (!keyboardAvoiding) {
    return <View style={styles.root}>{body}</View>;
  }

  return (
    <KeyboardAvoidingView
      style={styles.root}
      behavior={Platform.OS === "ios" ? "padding" : "height"}
      keyboardVerticalOffset={keyboardVerticalOffset}
    >
      {body}
    </KeyboardAvoidingView>
  );
}

const styles = StyleSheet.create({
  root: {
    flex: 1,
    backgroundColor: colors.bg,
  },
  fill: {
    flex: 1,
    backgroundColor: colors.bg,
  },
});
