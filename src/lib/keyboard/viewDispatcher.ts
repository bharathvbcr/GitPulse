// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { isMacOS, type HostOS } from "../platform";
import { hostPlatform } from "../stores/platformStore";
import {
  keymapStore,
  normalizeChord,
} from "../stores/keymapStore";
import {
  eventMatchesLenientDefault,
  findActionSpec,
  type KeyActionScope,
} from "./keymap";
import { isImeComposition } from "./imeGuard";
import { isModalOccupied } from "./modalOccupied";
import { isSurfaceShortcutVisible } from "../ui/shortcutGuards";

export type ViewActionScope = Exclude<KeyActionScope, "global" | "leader">;

export type ViewActionHandler = (event: KeyboardEvent) => boolean | void;

export interface ViewScopeRegistration {
  scope: ViewActionScope;
  /** Root element for visibility, inert, and optional target-containment checks. */
  getRoot: () => Element | null | undefined;
  /** Higher priority scopes are evaluated before lower priority ones (default 0). */
  priority?: number;
  /** Optional runtime activation gate (e.g. panel active or mode check). */
  isActive?: (event: KeyboardEvent) => boolean;
  /** When true, event.target must be contained inside root (unless allowBodyTarget permits document.body). */
  requireTargetInRoot?: boolean;
  /** Allow document.body as event.target when requireTargetInRoot is true. */
  allowBodyTarget?: boolean;
  /** CSS selector matching event.target ancestors that should bypass this scope. */
  excludeTargetSelector?: string;
  /** Also check document.activeElement against excludeTargetSelector. */
  checkActiveElementExclude?: boolean;
  /** Allow dispatching while a modal dialog is open (default false). */
  allowWhenModalOpen?: boolean;
  /** Action callbacks keyed by canonical UNIFIED_ACTION_CATALOG action ID. */
  handlers: Partial<Record<string, ViewActionHandler>>;
}

interface InternalRegistration {
  id: number;
  reg: ViewScopeRegistration;
}

const registrations: InternalRegistration[] = [];
let nextRegistrationId = 1;
let listenerAttached = false;

function isEditableTarget(target: EventTarget | null): boolean {
  if (!target || typeof target !== "object") return false;
  const el = target as { tagName?: string; isContentEditable?: boolean };
  if (el.isContentEditable === true) return true;
  const tag = el.tagName;
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT";
}

function closestMatches(target: unknown, selector: string): boolean {
  if (!target || typeof target !== "object") return false;
  const el = target as { closest?: (sel: string) => unknown };
  return typeof el.closest === "function" && Boolean(el.closest(selector));
}

function targetContainedIn(
  root: Element,
  target: EventTarget | null,
  doc: Document | null | undefined,
  allowBodyTarget: boolean,
): boolean {
  if (!target) return false;
  if (allowBodyTarget && doc?.body && target === doc.body) return true;
  if (typeof root.contains === "function" && target instanceof Node) {
    return root.contains(target);
  }
  return root === target;
}

function sortedRegistrations(): InternalRegistration[] {
  return [...registrations].sort((a, b) => {
    const prioDiff = (b.reg.priority ?? 0) - (a.reg.priority ?? 0);
    if (prioDiff !== 0) return prioDiff;
    return b.id - a.id;
  });
}

function resolveActionForScope(
  event: KeyboardEvent,
  reg: ViewScopeRegistration,
  mac: boolean,
  os: HostOS,
): string | null {
  const hit = keymapStore.resolve(event, reg.scope, mac, os);
  if (hit?.kind === "unbound") return null;
  if (hit?.kind === "action" && reg.handlers[hit.action]) {
    return hit.action;
  }
  // Check un-overridden lenient defaults (e.g. Backspace for tasks.delete_selected,
  // Cmd/Ctrl+Space for tasks.toggle_select_space, Alt+Shift+Arrow for conflicts.next/prev).
  for (const actionId of Object.keys(reg.handlers)) {
    const spec = findActionSpec(actionId);
    if (!spec || spec.scope !== reg.scope) continue;
    const bound = keymapStore.chordForAction(actionId, reg.scope);
    if (!bound) continue; // explicitly unbound
    if (normalizeChord(bound, mac) !== normalizeChord(spec.defaultConfig, mac)) continue; // overridden
    if (eventMatchesLenientDefault(actionId, event)) {
      return actionId;
    }
  }
  return null;
}

/**
 * Evaluates shared keyboard guards once and dispatches a `keydown` event to the
 * highest-priority eligible registered view scope.
 *
 * Returns true if a scope handler consumed the event.
 */
export function dispatchViewShortcutEvent(
  event: KeyboardEvent,
  options?: {
    doc?: Document | null;
    os?: HostOS;
    mac?: boolean;
  },
): boolean {
  if (event.defaultPrevented) return false;
  if (isImeComposition(event)) return false;

  const doc = options?.doc !== undefined ? options.doc : typeof document !== "undefined" ? document : null;
  const os = options?.os ?? get(hostPlatform).os;
  const mac = options?.mac ?? (os === "macos" ? true : os === "windows" || os === "linux" ? false : isMacOS());
  const modalOpen = doc ? isModalOccupied(doc) : false;
  const editable = isEditableTarget(event.target);

  for (const { reg } of sortedRegistrations()) {
    if (modalOpen && !reg.allowWhenModalOpen) continue;

    const root = reg.getRoot();
    if (!root) continue;
    if (!isSurfaceShortcutVisible(root, reg.allowWhenModalOpen ? null : doc)) continue;
    if (reg.isActive && !reg.isActive(event)) continue;

    if (reg.requireTargetInRoot) {
      if (!targetContainedIn(root, event.target, doc, Boolean(reg.allowBodyTarget))) {
        continue;
      }
    }

    if (reg.excludeTargetSelector) {
      if (closestMatches(event.target, reg.excludeTargetSelector)) continue;
      if (reg.checkActiveElementExclude && doc?.activeElement && closestMatches(doc.activeElement, reg.excludeTargetSelector)) {
        continue;
      }
    }

    const actionId = resolveActionForScope(event, reg, mac, os);
    if (!actionId) continue;

    const spec = findActionSpec(actionId);
    if (!spec?.allowInInput) {
      if (editable) continue;
      if (closestMatches(event.target, "[data-terminal-dock], [role='dialog']")) continue;
    }

    const handler = reg.handlers[actionId];
    if (!handler) continue;

    const consumed = handler(event);
    if (consumed !== false) {
      event.preventDefault();
      return true;
    }
  }

  return false;
}

function handleDocumentKeydown(event: KeyboardEvent): void {
  dispatchViewShortcutEvent(event);
}

function ensureDocumentListener(): void {
  if (listenerAttached || typeof document === "undefined") return;
  document.addEventListener("keydown", handleDocumentKeydown);
  listenerAttached = true;
}

function teardownDocumentListenerIfEmpty(): void {
  if (!listenerAttached || registrations.length > 0 || typeof document === "undefined") return;
  document.removeEventListener("keydown", handleDocumentKeydown);
  listenerAttached = false;
}

/**
 * Registers a view component's shortcut scope with the centralized dispatcher.
 * Returns an unsubscribe function suitable for returning from Svelte's `onMount`.
 */
export function registerViewScope(reg: ViewScopeRegistration): () => void {
  const id = nextRegistrationId++;
  registrations.push({ id, reg });
  ensureDocumentListener();
  return () => {
    const idx = registrations.findIndex((entry) => entry.id === id);
    if (idx !== -1) registrations.splice(idx, 1);
    teardownDocumentListenerIfEmpty();
  };
}

/** Clears all registered scopes and detaches the document listener (for tests). */
export function resetViewScopesForTests(): void {
  registrations.length = 0;
  teardownDocumentListenerIfEmpty();
}
