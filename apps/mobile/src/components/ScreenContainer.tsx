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
  const hasTop = edges.includes("top");
  const hasBottom = edges.includes("bottom");
  const hasLeft = edges.includes("left");
  const hasRight = edges.includes("right");

  const outerInsetStyle: ViewStyle = {
    paddingTop: hasTop ? insets.top : 0,
    paddingLeft: hasLeft ? insets.left : 0,
    paddingRight: hasRight ? insets.right : 0,
    paddingBottom: !scroll && hasBottom ? insets.bottom : 0,
  };

  const flattenedContent = StyleSheet.flatten(contentContainerStyle) as ViewStyle | undefined;
  const basePaddingBottom =
    typeof flattenedContent?.paddingBottom === "number"
      ? flattenedContent.paddingBottom
      : typeof flattenedContent?.paddingVertical === "number"
        ? flattenedContent.paddingVertical
        : typeof flattenedContent?.padding === "number"
          ? flattenedContent.padding
          : 0;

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
        style={[styles.screen, outerInsetStyle, style]}
        behavior={Platform.OS === "ios" ? "padding" : "height"}
        keyboardVerticalOffset={resolvedOffset}
      >
        {content}
      </KeyboardAvoidingView>
    );
  }

  return <View style={[styles.screen, outerInsetStyle, style]}>{content}</View>;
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
