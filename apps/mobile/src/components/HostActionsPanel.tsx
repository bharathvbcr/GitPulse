import { useState } from "react";
import { Pressable, StyleSheet, Text, TextInput, View } from "react-native";
import type {
  SessionSnapshot,
  WorkspaceRecipeKind,
  WorkspaceStepReceipt,
  WorkspaceTxPlan,
  WorkspaceTxResult,
} from "../protocol/types";
import { useControlPlane } from "../state/ControlPlaneContext";
import { colors, radii, spacing } from "../theme/tokens";
import { MONO_FONT_FAMILY } from "../ui";

const RECIPES: ReadonlyArray<{
  readonly kind: WorkspaceRecipeKind;
  readonly label: string;
  readonly subtitle: string;
  readonly needsCommitMessage?: boolean;
  readonly needsTargetBranch?: boolean;
  readonly needsStashMessage?: boolean;
}> = [
  {
    kind: "safe_stop_and_stash",
    label: "Safe Stop & Stash",
    subtitle: "Stop agent -> git stash push -u -> verify clean",
    needsStashMessage: true,
  },
  {
    kind: "commit_and_switch_branch",
    label: "Commit & Switch Branch",
    subtitle: "Stop agent -> git add -A -> git commit -> git checkout",
    needsCommitMessage: true,
    needsTargetBranch: true,
  },
  {
    kind: "stash_and_switch_branch",
    label: "Stash & Switch Branch",
    subtitle: "Stop agent -> git stash push -u -> git checkout",
    needsStashMessage: true,
    needsTargetBranch: true,
  },
  {
    kind: "agent_stop",
    label: "Stop Agent",
    subtitle: "Gracefully stop the running host agent process",
  },
  {
    kind: "agent_restart",
    label: "Restart Agent",
    subtitle: "Restart the host agent in this worktree",
  },
];

export function HostActionsPanel({ session }: { session: SessionSnapshot }) {
  const { state, requestWorkspaceTxPlan, launchNativeWorkspaceTxSheet } = useControlPlane();
  const [selectedRecipe, setSelectedRecipe] = useState<WorkspaceRecipeKind>("safe_stop_and_stash");
  const [commitMessage, setCommitMessage] = useState("");
  const [targetBranch, setTargetBranch] = useState("");
  const [stashMessage, setStashMessage] = useState("waylode: mobile safe stash");
  const [signingStatus, setSigningStatus] = useState<string | null>(null);
  const [signingBusy, setSigningBusy] = useState(false);

  const activeRecipe = RECIPES.find((r) => r.kind === selectedRecipe) ?? RECIPES[0];
  const plan: WorkspaceTxPlan | undefined = state.workspacePlans[session.session_key];
  const receipts: readonly WorkspaceStepReceipt[] =
    state.workspaceReceipts[session.session_key] ?? [];
  const result: WorkspaceTxResult | undefined = state.workspaceResults[session.session_key];

  const handleRequestPlan = () => {
    setSigningStatus(null);
    const requestId = `tx-plan-${Date.now()}`;
    requestWorkspaceTxPlan({
      request_id: requestId,
      session_key: session.session_key,
      recipe: selectedRecipe,
      commit_message: activeRecipe.needsCommitMessage ? commitMessage.trim() || undefined : undefined,
      target_branch: activeRecipe.needsTargetBranch ? targetBranch.trim() || undefined : undefined,
      stash_message: activeRecipe.needsStashMessage ? stashMessage.trim() || undefined : undefined,
      include_untracked: activeRecipe.needsStashMessage ? true : undefined,
    });
  };

  const handleSignAndExecute = async () => {
    if (!plan || signingBusy) return;
    setSigningBusy(true);
    setSigningStatus(null);
    try {
      const outcome = await launchNativeWorkspaceTxSheet(session, plan);
      if (outcome.status === "signed") {
        setSigningStatus("Hardware P-256 signature submitted to host broker.");
      } else {
        setSigningStatus(
          outcome.error_message ?? `Signing ${outcome.status}. No host mutations were executed.`,
        );
      }
    } catch (err) {
      setSigningStatus(err instanceof Error ? err.message : String(err));
    } finally {
      setSigningBusy(false);
    }
  };

  return (
    <View style={styles.wrap}>
      <View style={styles.hostOnlyNote}>
        <Text style={styles.hostOnlyTitle}>Host-Only Execution Broker</Text>
        <Text style={styles.hostOnlyBody}>
          All Git commands, agent lifecycle transitions, and rollback logs execute strictly on your
          host desktop. One hardware P-256 signature authorizes the exact dry-run plan below.
        </Text>
      </View>

      {/* Recipe Picker */}
      <Text style={styles.sectionTitle}>Queued Workspace Recipes</Text>
      <View style={styles.recipeList}>
        {RECIPES.map((recipe) => {
          const active = recipe.kind === selectedRecipe;
          return (
            <Pressable
              key={recipe.kind}
              style={[styles.recipeCard, active && styles.recipeCardActive]}
              onPress={() => setSelectedRecipe(recipe.kind)}
            >
              <Text style={styles.recipeLabel}>{recipe.label}</Text>
              <Text style={styles.recipeSub}>{recipe.subtitle}</Text>
            </Pressable>
          );
        })}
      </View>

      {/* Recipe Parameters */}
      {activeRecipe.needsCommitMessage && (
        <View style={styles.inputGroup}>
          <Text style={styles.inputLabel}>Commit Message</Text>
          <TextInput
            style={styles.input}
            value={commitMessage}
            onChangeText={setCommitMessage}
            placeholder="wip: checkpoint before switching branch"
            placeholderTextColor={colors.textDim}
          />
        </View>
      )}
      {activeRecipe.needsStashMessage && (
        <View style={styles.inputGroup}>
          <Text style={styles.inputLabel}>Stash Message</Text>
          <TextInput
            style={styles.input}
            value={stashMessage}
            onChangeText={setStashMessage}
            placeholder="waylode: mobile safe stash"
            placeholderTextColor={colors.textDim}
          />
        </View>
      )}
      {activeRecipe.needsTargetBranch && (
        <View style={styles.inputGroup}>
          <Text style={styles.inputLabel}>Target Branch</Text>
          <TextInput
            style={styles.input}
            value={targetBranch}
            onChangeText={setTargetBranch}
            placeholder="main"
            placeholderTextColor={colors.textDim}
            autoCapitalize="none"
          />
        </View>
      )}

      <Pressable style={styles.planBtn} onPress={handleRequestPlan}>
        <Text style={styles.planBtnText}>Plan Dry-Run on Host</Text>
      </Pressable>

      {/* Dry-Run Plan Preview */}
      {plan && (
        <View style={styles.planCard}>
          <View style={styles.rowBetween}>
            <Text style={styles.planTitle}>Dry-Run Plan • {plan.recipe}</Text>
            <Text style={styles.planDirty}>{plan.pre_dirty_files} dirty</Text>
          </View>
          <Text style={styles.planHash}>
            plan_sha256: {plan.plan_sha256.slice(0, 20)}…
          </Text>
          <Text style={styles.planMeta}>
            branch: {plan.pre_branch ?? "detached"} • tx: {plan.tx_id}
          </Text>

          {plan.warnings && plan.warnings.length > 0 && (
            <View style={styles.warnBox}>
              {plan.warnings.map((w, idx) => (
                <Text key={idx} style={styles.warnText}>
                  • {w}
                </Text>
              ))}
            </View>
          )}

          {plan.steps.map((step) => (
            <View key={step.step_index} style={styles.stepRow}>
              <Text style={styles.stepTitle}>
                {step.step_index + 1}. {step.label}
              </Text>
              <Text style={styles.stepCmd}>{step.command_preview}</Text>
              <Text style={styles.stepRollback}>Rollback: {step.rollback_hint}</Text>
            </View>
          ))}

          <Pressable
            style={[styles.signBtn, signingBusy && styles.signBtnDisabled]}
            onPress={() => void handleSignAndExecute()}
            disabled={signingBusy}
          >
            <Text style={styles.signBtnText}>
              {signingBusy
                ? "Awaiting Hardware Biometric Signature…"
                : "Sign Plan with Hardware P-256 & Execute"}
            </Text>
          </Pressable>

          {signingStatus && <Text style={styles.statusNote}>{signingStatus}</Text>}
        </View>
      )}

      {/* Rollback / Manual Recovery Banners */}
      {result && result.outcome === "rolled_back" && (
        <View style={styles.rollbackBanner}>
          <Text style={styles.rollbackTitle}>Transaction Rolled Back on Host</Text>
          <Text style={styles.rollbackBody}>
            {result.rollback_summary ??
              result.failure_reason ??
              "A step failed and completed steps were reverted on desktop."}
          </Text>
        </View>
      )}

      {result && result.outcome === "manual_recovery_required" && (
        <View style={styles.recoveryBanner}>
          <Text style={styles.recoveryTitle}>Manual Recovery Required on Host</Text>
          <Text style={styles.recoveryBody}>
            {result.manual_recovery_instructions ??
              result.failure_reason ??
              "Inspect git status on desktop to finish recovery."}
          </Text>
        </View>
      )}

      {result && result.outcome === "committed" && (
        <View style={styles.committedBanner}>
          <Text style={styles.committedTitle}>Transaction Committed</Text>
          <Text style={styles.committedBody}>
            Post-state: {result.post_branch ?? session.branch ?? "detached"} •{" "}
            {result.post_dirty_files ?? 0} dirty files
          </Text>
        </View>
      )}

      {/* Live Step Receipts */}
      {receipts.length > 0 && (
        <View style={styles.receiptsBox}>
          <Text style={styles.sectionTitle}>Live Host Step Receipts</Text>
          {receipts.map((receipt) => (
            <View
              key={`${receipt.tx_id}:${receipt.step_index}`}
              style={styles.receiptRow}
            >
              <View style={styles.rowBetween}>
                <Text style={styles.receiptStep}>
                  Step {receipt.step_index + 1} • {receipt.kind}
                </Text>
                <Text
                  style={[
                    styles.receiptStatus,
                    receipt.status === "succeeded"
                      ? styles.statusOk
                      : receipt.status === "failed" ||
                          receipt.status === "manual_recovery_required"
                        ? styles.statusErr
                        : styles.statusWarn,
                  ]}
                >
                  {receipt.status.toUpperCase()}
                </Text>
              </View>
              <Text style={styles.receiptSummary}>{receipt.summary}</Text>
              {receipt.error && <Text style={styles.receiptError}>{receipt.error}</Text>}
            </View>
          ))}
        </View>
      )}
    </View>
  );
}

const styles = StyleSheet.create({
  wrap: { gap: spacing.md },
  hostOnlyNote: {
    backgroundColor: colors.infoBg,
    borderWidth: 1,
    borderColor: colors.info,
    borderRadius: radii.md,
    padding: spacing.md,
  },
  hostOnlyTitle: { color: colors.info, fontSize: 12, fontWeight: "800", textTransform: "uppercase" },
  hostOnlyBody: { color: colors.text, fontSize: 12, lineHeight: 17, marginTop: 4 },
  sectionTitle: {
    fontSize: 12,
    fontWeight: "800",
    color: colors.textMuted,
    textTransform: "uppercase",
    letterSpacing: 0.4,
  },
  recipeList: { gap: spacing.xs },
  recipeCard: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
  },
  recipeCardActive: {
    backgroundColor: colors.infoBg,
    borderColor: colors.accent,
  },
  recipeLabel: { color: colors.text, fontSize: 14, fontWeight: "700" },
  recipeSub: { color: colors.textMuted, fontSize: 11, fontFamily: MONO_FONT_FAMILY, marginTop: 2 },
  inputGroup: { gap: 4 },
  inputLabel: { color: colors.textMuted, fontSize: 11, fontWeight: "700" },
  input: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    color: colors.text,
    paddingHorizontal: spacing.md,
    paddingVertical: spacing.sm,
    fontSize: 13,
  },
  planBtn: {
    backgroundColor: colors.surfaceElevated,
    borderWidth: 1,
    borderColor: colors.accent,
    borderRadius: radii.sm,
    paddingVertical: spacing.sm + 2,
    alignItems: "center",
  },
  planBtnText: { color: colors.accent, fontSize: 13, fontWeight: "800" },
  planCard: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.md,
    padding: spacing.md,
    gap: spacing.sm,
  },
  rowBetween: { flexDirection: "row", justifyContent: "space-between", alignItems: "center" },
  planTitle: { color: colors.text, fontSize: 14, fontWeight: "800" },
  planDirty: { color: colors.warning, fontSize: 11, fontWeight: "700" },
  planHash: { color: colors.accent, fontFamily: MONO_FONT_FAMILY, fontSize: 11 },
  planMeta: { color: colors.textDim, fontFamily: MONO_FONT_FAMILY, fontSize: 11 },
  warnBox: {
    backgroundColor: colors.warningBg,
    borderWidth: 1,
    borderColor: colors.warning,
    borderRadius: radii.sm,
    padding: spacing.sm,
    gap: 2,
  },
  warnText: { color: colors.warning, fontSize: 12 },
  stepRow: {
    borderTopWidth: 1,
    borderTopColor: colors.border,
    paddingTop: spacing.xs,
    gap: 2,
  },
  stepTitle: { color: colors.text, fontSize: 13, fontWeight: "700" },
  stepCmd: { color: colors.textMuted, fontFamily: MONO_FONT_FAMILY, fontSize: 11 },
  stepRollback: { color: colors.textDim, fontSize: 11 },
  signBtn: {
    marginTop: spacing.xs,
    backgroundColor: colors.accent,
    borderRadius: radii.sm,
    paddingVertical: spacing.md,
    alignItems: "center",
  },
  signBtnDisabled: { opacity: 0.6 },
  signBtnText: { color: colors.bg, fontSize: 13, fontWeight: "800" },
  statusNote: { color: colors.textMuted, fontSize: 12 },
  rollbackBanner: {
    backgroundColor: colors.warningBg,
    borderWidth: 1,
    borderColor: colors.warning,
    borderRadius: radii.md,
    padding: spacing.md,
  },
  rollbackTitle: { color: colors.warning, fontSize: 13, fontWeight: "800" },
  rollbackBody: { color: colors.text, fontSize: 12, marginTop: 4, lineHeight: 17 },
  recoveryBanner: {
    backgroundColor: colors.dangerBg,
    borderWidth: 1,
    borderColor: colors.danger,
    borderRadius: radii.md,
    padding: spacing.md,
  },
  recoveryTitle: { color: colors.danger, fontSize: 13, fontWeight: "800" },
  recoveryBody: { color: colors.text, fontSize: 12, fontFamily: MONO_FONT_FAMILY, marginTop: 4, lineHeight: 17 },
  committedBanner: {
    backgroundColor: colors.successBg,
    borderWidth: 1,
    borderColor: colors.success,
    borderRadius: radii.md,
    padding: spacing.md,
  },
  committedTitle: { color: colors.success, fontSize: 13, fontWeight: "800" },
  committedBody: { color: colors.text, fontSize: 12, marginTop: 4 },
  receiptsBox: { gap: spacing.xs },
  receiptRow: {
    backgroundColor: colors.surface,
    borderWidth: 1,
    borderColor: colors.border,
    borderRadius: radii.sm,
    padding: spacing.sm,
    gap: 2,
  },
  receiptStep: { color: colors.text, fontSize: 12, fontWeight: "700" },
  receiptStatus: { fontSize: 10, fontWeight: "800" },
  statusOk: { color: colors.success },
  statusWarn: { color: colors.warning },
  statusErr: { color: colors.danger },
  receiptSummary: { color: colors.textMuted, fontSize: 12 },
  receiptError: { color: colors.danger, fontFamily: MONO_FONT_FAMILY, fontSize: 11 },
});
