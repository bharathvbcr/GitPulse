package com.gitpulse.crypto

import android.app.AlertDialog
import android.content.Context
import android.graphics.Color
import android.graphics.Typeface
import android.util.Base64
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricPrompt
import androidx.core.content.ContextCompat
import androidx.fragment.app.FragmentActivity
import expo.modules.kotlin.AppContext
import expo.modules.kotlin.viewevent.EventDispatcher
import expo.modules.kotlin.views.ExpoView
import java.util.UUID

/**
 * Native Android Approval Confirmation Sheet (Opus M1 & M3).
 * Calls Rust `render_canonical_tool_input` + `hash_canonical` (board #18) so the exact
 * canonical JSON rendered natively matches the signed `input_sha256`.
 */
object WaylodeApprovalSheetPresenter {
    internal fun present(
        activity: FragmentActivity,
        request: Map<String, Any?>,
        deviceId: String,
        prepareSignature: () -> PreparedP256Signature,
        onOutcome: (Map<String, Any?>) -> Unit,
    ) {
        val hostId = request["host_id"] as? String ?: ""
        val ticketId = request["ticket_id"] as? String ?: ""
        val toolName = request["tool_name"] as? String ?: ""
        val toolInputJson = request["tool_input_json"] as? String ?: ""
        val cwd = request["cwd"] as? String ?: ""
        val expectedSha = request["expected_input_sha256"] as? String ?: ""
        val repoLabel = request["repo_label"] as? String ?: ""
        val worktreeLabel = request["worktree_label"] as? String
        val harnessLabel = request["harness_label"] as? String ?: ""
        val expiresAtSecs = (request["expires_at"] as? Number)?.toLong() ?: 0L

        if (ticketId.isEmpty() || toolName.isEmpty() || expectedSha.isEmpty()) {
            onOutcome(mapOf("status" to "cancelled", "error_message" to "Malformed approval request"))
            return
        }

        val canonicalRendered: String
        val computedSha: String
        try {
            canonicalRendered = WaylodeRustBridge.nativeRenderCanonicalToolInput(
                toolName,
                toolInputJson,
                cwd,
            )
            computedSha = WaylodeRustBridge.nativeHashCanonical(toolName, toolInputJson, cwd)
        } catch (e: Throwable) {
            onOutcome(
                mapOf(
                    "status" to "hash_mismatch",
                    "error_message" to "Rust canonical render/hash failed: ${e.message}",
                ),
            )
            return
        }

        if (!computedSha.equals(expectedSha, ignoreCase = true)) {
            onOutcome(
                mapOf(
                    "status" to "hash_mismatch",
                    "computed_input_sha256" to computedSha,
                    "error_message" to "Canonical payload hash mismatch; refusing to sign.",
                ),
            )
            return
        }

        var settled = false
        var isSigning = false
        val actionButtons = mutableListOf<Button>()

        fun dp(value: Int): Int = (value * activity.resources.displayMetrics.density).toInt()

        fun setButtonsEnabled(enabled: Boolean) {
            for (button in actionButtons) {
                button.isEnabled = enabled
                button.alpha = if (enabled) 1.0f else 0.5f
            }
        }

        fun finish(outcome: Map<String, Any?>) {
            if (!settled) {
                settled = true
                onOutcome(outcome)
            }
        }

        val container = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(16), dp(14), dp(16), dp(14))
            setBackgroundColor(Color.parseColor("#0F172A"))
        }

        val wtSuffix = if (!worktreeLabel.isNullOrEmpty()) " ($worktreeLabel)" else ""
        val metaView = TextView(activity).apply {
            text = "Tool: $toolName\nRepo: $repoLabel$wtSuffix\nHarness: $harnessLabel\nCWD: $cwd\nVerified SHA-256: $computedSha"
            typeface = Typeface.MONOSPACE
            textSize = 12f
            setTextColor(Color.parseColor("#CBD5E1"))
        }

        val payloadScroll = ScrollView(activity).apply {
            setBackgroundColor(Color.parseColor("#020617"))
            setPadding(dp(12), dp(12), dp(12), dp(12))
            addView(
                TextView(activity).apply {
                    text = canonicalRendered
                    typeface = Typeface.MONOSPACE
                    textSize = 12f
                    setTextColor(Color.parseColor("#E2E8F0"))
                },
            )
        }

        container.addView(metaView)
        container.addView(
            payloadScroll,
            LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                dp(200),
            ).apply {
                topMargin = dp(12)
                bottomMargin = dp(12)
            },
        )

        val rootScroll = ScrollView(activity).apply {
            isFillViewport = true
            addView(container)
        }

        val dialog = AlertDialog.Builder(activity)
            .setTitle("Hardware-Signed Approval")
            .setView(rootScroll)
            .setOnCancelListener { finish(mapOf("status" to "cancelled")) }
            .create()

        fun triggerBiometricSign(decision: String) {
            if (isSigning || settled) return
            if (decision != "allow_once" && decision != "deny" && decision != "deny_and_interrupt") {
                finish(mapOf("status" to "cancelled", "error_message" to "Forbidden decision"))
                dialog.dismiss()
                return
            }

            val issuedAt = System.currentTimeMillis() / 1000L
            if (issuedAt >= expiresAtSecs) {
                finish(mapOf("status" to "expired", "error_message" to "Approval ticket expired"))
                dialog.dismiss()
                return
            }

            isSigning = true
            setButtonsEnabled(false)

            try {
                val nonce = UUID.randomUUID().toString()
                val signingBytes = WaylodeRustBridge.nativeBuildApprovalSigningBytes(
                    hostId = hostId,
                    ticketId = ticketId,
                    inputSha256 = computedSha,
                    decision = decision,
                    nonce = nonce,
                    issuedAt = issuedAt,
                    expiresAt = expiresAtSecs,
                    stepUpConfirmed = true,
                )

                val (signature, keyRegenerated) = prepareSignature()
                val executor = ContextCompat.getMainExecutor(activity)
                val prompt = BiometricPrompt(
                    activity,
                    executor,
                    object : BiometricPrompt.AuthenticationCallback() {
                        override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                            try {
                                val unlocked = requireNotNull(result.cryptoObject?.signature)
                                unlocked.update(signingBytes)
                                val sigDer = unlocked.sign()
                                dialog.dismiss()
                                val outcome = mutableMapOf<String, Any?>(
                                    "status" to "signed",
                                    "computed_input_sha256" to computedSha,
                                    "signed_decision" to mapOf(
                                        "host_id" to hostId,
                                        "ticket_id" to ticketId,
                                        "input_sha256" to computedSha,
                                        "decision" to decision,
                                        "nonce" to nonce,
                                        "issued_at" to issuedAt,
                                        "expires_at" to expiresAtSecs,
                                        "device_id" to deviceId,
                                        "step_up_confirmed" to true,
                                        "sig_p256_der_b64" to Base64.encodeToString(sigDer, Base64.NO_WRAP),
                                    ),
                                )
                                if (keyRegenerated) {
                                    outcome["key_regenerated"] = true
                                }
                                finish(outcome)
                            } catch (e: Throwable) {
                                dialog.dismiss()
                                finish(mapOf("status" to "biometric_failed", "error_message" to e.message))
                            }
                        }

                        override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                            val status = when (errorCode) {
                                BiometricPrompt.ERROR_USER_CANCELED,
                                BiometricPrompt.ERROR_NEGATIVE_BUTTON,
                                BiometricPrompt.ERROR_CANCELED,
                                -> "cancelled"
                                else -> "biometric_failed"
                            }
                            dialog.dismiss()
                            finish(mapOf("status" to status, "error_message" to errString.toString()))
                        }
                    },
                )

                val promptInfo = BiometricPrompt.PromptInfo.Builder()
                    .setTitle("Authorize $toolName")
                    .setSubtitle("Sign $decision with StrongBox P-256 key")
                    .setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG)
                    .setNegativeButtonText("Cancel")
                    .build()

                prompt.authenticate(promptInfo, BiometricPrompt.CryptoObject(signature))
            } catch (e: Throwable) {
                dialog.dismiss()
                finish(
                    mapOf(
                        "status" to "biometric_failed",
                        "error_message" to (e.message ?: "Failed to initiate biometric signing"),
                    ),
                )
            }
        }

        fun addActionButton(title: String, colorHex: String, onClick: () -> Unit) {
            val btn = Button(activity).apply {
                text = title
                setBackgroundColor(Color.parseColor(colorHex))
                setTextColor(Color.WHITE)
                setOnClickListener { onClick() }
            }
            actionButtons.add(btn)
            container.addView(
                btn,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { topMargin = dp(8) },
            )
        }

        addActionButton("Allow Once (Biometric / StrongBox)", "#16A34A") {
            triggerBiometricSign("allow_once")
        }
        addActionButton("Deny", "#DC2626") {
            triggerBiometricSign("deny")
        }
        addActionButton("Deny & Interrupt Session", "#991B1B") {
            triggerBiometricSign("deny_and_interrupt")
        }
        addActionButton("Cancel", "#334155") {
            if (isSigning) return@addActionButton
            dialog.dismiss()
            finish(mapOf("status" to "cancelled"))
        }

        dialog.show()
    }
}

class WaylodeApprovalSheetView(context: Context, appContext: AppContext) : ExpoView(context, appContext) {
    val onOutcome by EventDispatcher()
    private val infoLabel = TextView(context).apply {
        typeface = Typeface.MONOSPACE
        textSize = 12f
        setTextColor(Color.WHITE)
        setPadding(24, 24, 24, 24)
    }

    init {
        addView(infoLabel)
    }

    fun configure(request: Map<String, Any?>) {
        val tool = request["tool_name"] as? String ?: "Unknown"
        val sha = request["expected_input_sha256"] as? String ?: ""
        infoLabel.text = "Native Approval Surface: $tool\nSHA-256: $sha"
    }
}
