import { colors } from "../theme/tokens";

export const MIN_TOUCH_TARGET_IOS = 44;
export const MIN_TOUCH_TARGET_ANDROID = 48;

export function getMinTouchTargetHeight(os: string): number {
  return os === "android" ? MIN_TOUCH_TARGET_ANDROID : MIN_TOUCH_TARGET_IOS;
}

export function getMonoFontFamily(os: string): string {
  return os === "ios" ? "Menlo" : "monospace";
}

export type ButtonVariant =
  | "primary"
  | "secondary"
  | "secondaryAccent"
  | "success"
  | "warning"
  | "danger"
  | "ghost";

export interface ButtonVariantPalette {
  readonly bg: string;
  readonly border: string;
  readonly fg: string;
  /** Reference background used for contrast verification when `bg` is transparent. */
  readonly contrastBg: string;
}

/**
 * WCAG AA (>= 4.5:1) verified button palettes.
 * Light-saturated fills (`accent`, `success`, `warning`) pair with `colors.bg` (#090D16) text;
 * dark surfaces (`surfaceElevated`, `dangerBg`, `ghost`) pair with light foreground text.
 */
export const BUTTON_VARIANTS: Readonly<Record<ButtonVariant, ButtonVariantPalette>> = {
  primary: {
    bg: colors.accent,
    border: colors.accent,
    fg: colors.bg,
    contrastBg: colors.accent,
  },
  secondary: {
    bg: colors.surfaceElevated,
    border: colors.border,
    fg: colors.text,
    contrastBg: colors.surfaceElevated,
  },
  secondaryAccent: {
    bg: colors.surfaceElevated,
    border: colors.accent,
    fg: colors.text,
    contrastBg: colors.surfaceElevated,
  },
  success: {
    bg: colors.success,
    border: colors.success,
    fg: colors.bg,
    contrastBg: colors.success,
  },
  warning: {
    bg: colors.warning,
    border: colors.warning,
    fg: colors.bg,
    contrastBg: colors.warning,
  },
  danger: {
    bg: colors.dangerBg,
    border: colors.danger,
    fg: colors.dangerText,
    contrastBg: colors.dangerBg,
  },
  ghost: {
    bg: "transparent",
    border: "transparent",
    fg: colors.text,
    contrastBg: colors.surface,
  },
};

export const CHIP_PALETTE = {
  default: {
    bg: colors.surface,
    border: colors.border,
    fg: colors.textMuted,
  },
  selected: {
    bg: colors.infoBg,
    border: colors.accent,
    fg: colors.text,
  },
} as const;
