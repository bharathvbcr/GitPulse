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
import { colors } from "../theme/tokens";

export type SafeAreaEdge = "top" | "right" | "bottom" | "left";

export interface ScreenContainerProps {
  readonly children: ReactNode;
  /** Safe-area edges to pad. Defaults to bottom + horizontal (Stack header owns top). */
  readonly edges?: ReadonlyArray<SafeAreaEdge>;
  /** Render a vertical ScrollView inside the container. */
  readonly scroll?: boolean;
  /** Wrap content in KeyboardAvoidingView (`padding` on iOS, `height` on Android). */
  readonly keyboardAvoiding?: boolean;
  /** Optional vertical offset override for KeyboardAvoidingView. */
  readonly keyboardVerticalOffset?: number;
  /** Controls tap handling while keyboard is open when `scroll` is enabled. */
  readonly keyboardShouldPersistTaps?: "always" | "never" | "handled";
  readonly style?: StyleProp<ViewStyle>;
  readonly contentContainerStyle?: StyleProp<ViewStyle>;
}

const DEFAULT_EDGES: ReadonlyArray<SafeAreaEdge> = ["left", "right", "bottom"];

/**
 * Resolves a numeric edge padding from a flattened `ViewStyle`, respecting
 * React Native precedence (`padding<Edge>` > `paddingVertical`/`paddingHorizontal` > `padding` > 0).
 */
export function resolveEdgePadding(
  flat: ViewStyle | undefined,
  edge: SafeAreaEdge,
): number {
  if (!flat) return 0;
  const edgeVal =
    edge === "top"
      ? flat.paddingTop
      : edge === "bottom"
        ? flat.paddingBottom
        : edge === "left"
          ? flat.paddingLeft
          : flat.paddingRight;
  if (typeof edgeVal === "number") return edgeVal;

  const axisVal =
    edge === "top" || edge === "bottom"
      ? flat.paddingVertical
      : flat.paddingHorizontal;
  if (typeof axisVal === "number") return axisVal;

  return typeof flat.padding === "number" ? flat.padding : 0;
}

/**
 * Computes outer container edge padding by adding selected safe-area insets
 * onto any caller-provided padding so shorthand `padding` is preserved even
 * when an inset is 0.
 */
export function computeOuterInsetStyle(
  callerStyle: ViewStyle | undefined,
  insets: { top: number; right: number; bottom: number; left: number },
  edges: ReadonlyArray<SafeAreaEdge>,
  scroll: boolean,
): ViewStyle {
  const paddingTop =
    edges.includes("top") && insets.top > 0
      ? resolveEdgePadding(callerStyle, "top") + insets.top
      : undefined;
  const paddingLeft =
    edges.includes("left") && insets.left > 0
      ? resolveEdgePadding(callerStyle, "left") + insets.left
      : undefined;
  const paddingRight =
    edges.includes("right") && insets.right > 0
      ? resolveEdgePadding(callerStyle, "right") + insets.right
      : undefined;
  const paddingBottom =
    !scroll && edges.includes("bottom") && insets.bottom > 0
      ? resolveEdgePadding(callerStyle, "bottom") + insets.bottom
      : undefined;

  return {
    ...(paddingTop !== undefined ? { paddingTop } : {}),
    ...(paddingLeft !== undefined ? { paddingLeft } : {}),
    ...(paddingRight !== undefined ? { paddingRight } : {}),
    ...(paddingBottom !== undefined ? { paddingBottom } : {}),
  };
}

/**
 * Shared responsive screen wrapper that applies safe-area insets from
 * `SafeAreaProvider` and optional platform-aware `KeyboardAvoidingView`
 * without adding third-party layout dependencies.
 */
export function ScreenContainer({
  children,
  edges = DEFAULT_EDGES,
  scroll = false,
  keyboardAvoiding = false,
  keyboardVerticalOffset,
  keyboardShouldPersistTaps = "handled",
  style,
  contentContainerStyle,
}: ScreenContainerProps) {
  const insets = useSafeAreaInsets();
  const hasBottom = edges.includes("bottom");

  const flattenedOuter = StyleSheet.flatten(style) as ViewStyle | undefined;
  const outerInsetStyle = computeOuterInsetStyle(flattenedOuter, insets, edges, scroll);

  const flattenedContent = StyleSheet.flatten(contentContainerStyle) as ViewStyle | undefined;
  const basePaddingBottom = resolveEdgePadding(flattenedContent, "bottom");

  const scrollBottomStyle: ViewStyle | undefined =
    scroll && hasBottom && insets.bottom > 0
      ? { paddingBottom: basePaddingBottom + insets.bottom }
      : undefined;

  const content = scroll ? (
    <ScrollView
      style={styles.flex}
      contentContainerStyle={[contentContainerStyle, scrollBottomStyle]}
      keyboardShouldPersistTaps={keyboardShouldPersistTaps}
      keyboardDismissMode="on-drag"
    >
      {children}
    </ScrollView>
  ) : (
    children
  );

  if (keyboardAvoiding) {
    const resolvedOffset =
      keyboardVerticalOffset ?? (Platform.OS === "ios" ? insets.top + 44 : 0);

    return (
      <KeyboardAvoidingView
        style={[styles.screen, style, outerInsetStyle]}
        behavior={Platform.OS === "ios" ? "padding" : "height"}
        keyboardVerticalOffset={resolvedOffset}
      >
        {content}
      </KeyboardAvoidingView>
    );
  }

  return <View style={[styles.screen, style, outerInsetStyle]}>{content}</View>;
}

const styles = StyleSheet.create({
  screen: {
    flex: 1,
    backgroundColor: colors.bg,
  },
  flex: {
    flex: 1,
  },
});
