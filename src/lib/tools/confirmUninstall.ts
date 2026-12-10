import { askConfirm } from "../stores/modalStore";
import { COPY_CATALOG } from "../ui/copy/catalog";
import { uninstallExternalTool, type ExternalTool } from "./externalTools";

export interface UninstallDeps {
  askConfirm: typeof askConfirm;
  uninstallExternalTool: typeof uninstallExternalTool;
}

/**
 * Asks, in the app's own dialog, before removing a GitPulse-owned CLI.
 *
 * `window.confirm` returns null under WKWebView (see `modalStore`), so the
 * previous `!window.confirm(...)` guard read every click as a "no" and the
 * button did nothing at all. Resolves true only when the uninstall ran.
 */
export async function confirmAndUninstall(
  tool: ExternalTool,
  deps: UninstallDeps = { askConfirm, uninstallExternalTool },
): Promise<boolean> {
  const copy = COPY_CATALOG.dialogs.confirmUninstall(tool);
  const confirmed = await deps.askConfirm({
    title: copy.title,
    message: copy.message,
    confirmLabel: copy.confirmLabel,
    destructive: true,
  });
  if (!confirmed) return false;
  await deps.uninstallExternalTool(tool);
  return true;
}
