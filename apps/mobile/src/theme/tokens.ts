import { Platform } from "react-native";

export const colors = {
  bg: "#090D16",
  surface: "#111827",
  surfaceElevated: "#1E293B",
  border: "#263248",
  text: "#F8FAFC",
  textMuted: "#94A3B8",
  textDim: "#64748B",
  accent: "#38BDF8",
  onAccent: "#090D16",
  success: "#22C55E",
  onSuccess: "#090D16",
  successBg: "#052E16",
  warning: "#F59E0B",
  warningBg: "#451A03",
  danger: "#EF4444",
  dangerBg: "#450A0A",
  info: "#60A5FA",
  infoBg: "#172554",
  diffAddBg: "#06331F",
  diffAddWordBg: "#14532D",
  diffDelBg: "#3B0D14",
  diffDelWordBg: "#7F1D1D",
  diffHdrBg: "#172554",
} as const;

export const fonts = {
  mono: Platform.select({
    ios: "Menlo",
    android: "monospace",
    default: "monospace",
  }) as string,
} as const;

export const touchTargets = {
  minHeight: Platform.select({
    ios: 44,
    android: 48,
    default: 44,
  }) as number,
} as const;

export const spacing = {
  xs: 4,
  sm: 8,
  md: 12,
  lg: 16,
  xl: 24,
} as const;

export const radii = {
  sm: 6,
  md: 10,
  lg: 14,
  pill: 999,
} as const;
