import type { SlotTone, UIExtensionSlotId } from "../ui/slotRegistry";

export interface ModPaletteCommand {
  readonly id: string;
  readonly label: string;
  readonly description?: string | null;
  readonly action_id: string;
  readonly shortcut?: string | null;
}

/** Wire format of a validated Rust `ModSlotNode` (`snake_case` `action_id` on button nodes). */
export type ModSlotNode =
  | { readonly kind: "text"; readonly text: string; readonly title?: string | null; readonly tone?: SlotTone | null }
  | { readonly kind: "badge"; readonly text: string; readonly title?: string | null; readonly tone?: SlotTone | null }
  | {
      readonly kind: "button";
      readonly label: string;
      readonly title?: string | null;
      readonly action_id: string;
      readonly tone?: SlotTone | null;
    }
  | { readonly kind: "divider" }
  | { readonly kind: "progress"; readonly label: string; readonly value: number; readonly max?: number | null }
  | { readonly kind: "spacer" };
export type ModSlotNodeManifest = ModSlotNode;

export interface ModSlotContributionManifest {
  readonly id: string;
  readonly slot: UIExtensionSlotId | string;
  readonly priority?: number | null;
  readonly requires_feature?: string | null;
  readonly node: ModSlotNodeManifest;
}

export interface ModManifest {
  readonly schema: "waylode-mod/1";
  readonly id: string;
  readonly name: string;
  readonly version: string;
  readonly description: string;
  readonly author: string;
  readonly tier: number;
  readonly requires_features: readonly string[];
  readonly css_file?: string | null;
  readonly palette_commands: readonly ModPaletteCommand[];
  readonly slots: readonly ModSlotContributionManifest[];
}

export interface InstalledModView {
  readonly manifest: ModManifest;
  readonly enabled: boolean;
  readonly active: boolean;
  readonly contentSha256: string;
  readonly needsConsent: boolean;
  readonly consentReason: string | null;
  readonly sanitizedCss: string | null;
  /** Size of the CSS file as read; `sanitizedCss` is all of what would apply. */
  readonly cssBytes?: number | null;
  readonly cssWarnings: string[];
  readonly blockedByFeatures: string[];
  readonly error: string | null;
  readonly installDir: string;
}

export interface SafeModeChange {
  readonly safeMode: boolean;
  readonly safeModeReason: string | null;
}

export interface ModsDeltaEvent {
  readonly sequence: number;
  readonly added: InstalledModView[];
  readonly updated: InstalledModView[];
  readonly removed: string[];
  readonly safeModeChanged: SafeModeChange | null;
  readonly stateError?: string | null;
}

export interface ModsSnapshot {
  readonly sequence: number;
  readonly safeMode: boolean;
  readonly safeModeReason: string | null;
  readonly modsDir: string;
  /** Set when the saved approvals could not be read: every mod is then off. */
  readonly stateError?: string | null;
  readonly mods: InstalledModView[];
}

/** What the store holds: the wire snapshot, plus the client-side reason when it could not be read. */
export interface ModsState extends ModsSnapshot {
  /** Set when the mods could not be read; nothing is active then. */
  readonly error?: string | null;
  /** True while `cmd_mods_list` is in flight. */
  readonly loading?: boolean;
  /** True once at least one mods snapshot (or failure) has been adopted. */
  readonly initialized?: boolean;
}
