// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { canonical, type SettingConflict } from "./folderSync";

const LABELS: Record<string, string> = {
  accent: "Accent colour",
  customAccent: "Custom accent colour",
  density: "Density",
  radiusScale: "Corner roundness",
  fontUi: "Interface font",
  fontMono: "Code font",
  uiFontScale: "Text size",
  reduceMotion: "Reduce motion",
  reduceTransparency: "Reduce transparency",
  statusBarMode: "Status bar",
  statusBarWidgets: "Status bar items",
  sidebarSide: "Sidebar side",
  terminalDockPosition: "Terminal position",
  hiddenViews: "Hidden views",
  hiddenSections: "Hidden sections",
  viewOrder: "Order of views",
  hiddenSurfaces: "Hidden surfaces",
  showHarnessBadges: "Agent badges",
  showGraphAvatars: "Graph avatars",
  diffLayout: "Diff layout",
  diffWordWrap: "Diff word wrap",
  diffSyntaxHighlight: "Diff syntax colours",
  tabWidth: "Tab width",
  disabledFeatures: "Features turned off",
  keybindings: "Keyboard shortcuts",
};

export function settingLabel(key: string): string {
  return LABELS[key] ?? key;
}

function plain(value: unknown): string {
  if (typeof value === "boolean") return value ? "on" : "off";
  if (value === "" || value === null || value === undefined) return "not set";
  if (Array.isArray(value)) return value.length === 0 ? "none" : value.map(plain).join(", ");
  if (typeof value === "object") return canonical(value);
  return String(value);
}

/** Said once already, beside the shortcuts themselves. */
const REPEATED = new Set(["version", "preset", "leader_key"]);

/** Every value inside, by its path: shortcuts are maps of maps. */
function leaves(value: unknown, path = "", out = new Map<string, string>()): Map<string, string> {
  if (value !== null && typeof value === "object" && !Array.isArray(value)) {
    for (const [key, inner] of Object.entries(value)) {
      if (path === "keys" && REPEATED.has(key)) continue;
      leaves(inner, path && path !== "keys" ? `${path} ${key}` : key, out);
    }
  } else if (path) out.set(path, plain(value));
  return out;
}

export interface SettingDifference {
  /** Which part of the setting; empty when it is all of it. */
  name: string;
  local: string;
  file: string;
}

/** Everything that differs. Nothing is left out: the person is agreeing to it. */
export function describeSetting({ local, file }: SettingConflict): SettingDifference[] {
  const nested = (value: unknown) => value !== null && typeof value === "object" && !Array.isArray(value);
  if (!nested(local) || !nested(file)) return [{ name: "", local: plain(local), file: plain(file) }];
  const here = leaves(local);
  const there = leaves(file);
  return [...new Set([...here.keys(), ...there.keys()])]
    .filter((name) => here.get(name) !== there.get(name))
    .sort()
    .map((name) => ({ name, local: here.get(name) ?? "not set", file: there.get(name) ?? "not set" }));
}
