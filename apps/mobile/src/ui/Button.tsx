import type { ReactNode } from "react";
import {
  Platform,
  Pressable,
  StyleSheet,
  Text,
  View,
  type StyleProp,
  type TextStyle,
  type ViewStyle,
} from "react-native";
import { colors, radii, spacing } from "../theme/tokens";
import {
  BUTTON_VARIANTS,
  getMinTouchTargetHeight,
  type ButtonVariant,
} from "./constants";
import { MonoText } from "./MonoText";

export interface ButtonProps {
  readonly label?: string;
  readonly children?: ReactNode;
  readonly onPress?: () => void;
  readonly variant?: ButtonVariant;
  readonly size?: "sm" | "md";
  readonly fullWidth?: boolean;
  readonly disabled?: boolean;
  readonly loading?: boolean;
  readonly mono?: boolean;
  readonly active?: boolean;
  readonly rightAccessory?: ReactNode;
  readonly accessibilityLabel?: string;
  readonly testID?: string;
  readonly style?: StyleProp<ViewStyle>;
  readonly textStyle?: StyleProp<TextStyle>;
}

const MIN_TOUCH_HEIGHT = getMinTouchTargetHeight(Platform.OS);

/**
 * Accessible button primitive enforcing >= 44pt (iOS) / >= 48dp (Android) touch targets
 * and WCAG AA (>= 4.5:1) foreground/background contrast across all variants.
 */
export function Button({
  label,
  children,
  onPress,
  variant = "secondary",
  size = "md",
  fullWidth = false,
  disabled = false,
  loading = false,
  mono = false,
  active = false,
  rightAccessory,
  accessibilityLabel,
  testID,
  style,
  textStyle,
}: ButtonProps) {
  const palette = BUTTON_VARIANTS[variant];
  const isDisabled = disabled || loading;
  const LabelComponent = mono ? MonoText : Text;

  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={accessibilityLabel ?? label}
      accessibilityState={{ disabled: isDisabled, selected: active || undefined }}
      testID={testID}
      disabled={isDisabled}
      onPress={onPress}
      style={({ pressed }) => [
        styles.base,
        size === "sm" ? styles.sizeSm : styles.sizeMd,
        fullWidth && styles.fullWidth,
        {
          backgroundColor: active ? colors.infoBg : palette.bg,
          borderColor: active ? colors.accent : palette.border,
        },
        rightAccessory ? styles.spaceBetween : styles.centered,
        pressed && !isDisabled && styles.pressed,
        isDisabled && styles.disabled,
        style,
      ]}
    >
      {children ?? (
        <LabelComponent
          style={[
            styles.label,
            size === "sm" ? styles.labelSm : styles.labelMd,
            { color: active ? colors.text : palette.fg },
            textStyle,
          ]}
          numberOfLines={2}
        >
          {label}
        </LabelComponent>
      )}
      {rightAccessory ? <View style={styles.accessory}>{rightAccessory}</View> : null}
    </Pressable>
  );
}

const styles = StyleSheet.create({
  base: {
    flexDirection: "row",
    alignItems: "center",
    borderWidth: 1,
    borderRadius: radii.sm,
    minWidth: MIN_TOUCH_HEIGHT,
  },
  centered: {
    justifyContent: "center",
  },
  spaceBetween: {
    justifyContent: "space-between",
  },
  sizeSm: {
    minHeight: MIN_TOUCH_HEIGHT,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.xs,
  },
  sizeMd: {
    minHeight: Math.max(48, MIN_TOUCH_HEIGHT),
    paddingHorizontal: spacing.lg,
    paddingVertical: spacing.sm,
  },
  fullWidth: {
    width: "100%",
  },
  label: {
    fontWeight: "700",
    textAlign: "center",
    flexShrink: 1,
  },
  labelSm: {
    fontSize: 13,
  },
  labelMd: {
    fontSize: 14,
  },
  accessory: {
    marginLeft: spacing.sm,
    flexShrink: 0,
  },
  pressed: {
    opacity: 0.85,
  },
  disabled: {
    opacity: 0.45,
  },
});
