import { Platform, StyleSheet, Text, type TextProps } from "react-native";
import { colors } from "../theme/tokens";
import { getMonoFontFamily } from "./constants";

export const MONO_FONT_FAMILY = getMonoFontFamily(Platform.OS);

/**
 * Platform-aware monospace text primitive (`Menlo` on iOS, `monospace` on Android).
 * Prevents Android from silently falling back from hardcoded `"Courier"` to proportional Roboto.
 */
export function MonoText({ style, ...rest }: TextProps) {
  return <Text {...rest} style={[styles.mono, style]} />;
}

const styles = StyleSheet.create({
  mono: {
    fontFamily: MONO_FONT_FAMILY,
    color: colors.text,
  },
});
