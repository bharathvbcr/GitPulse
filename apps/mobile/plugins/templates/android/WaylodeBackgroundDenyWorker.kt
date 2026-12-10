package com.gitpulse.mobile.push

import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import androidx.core.app.NotificationCompat
import androidx.work.Worker
import androidx.work.WorkerParameters
import com.gitpulse.crypto.WaylodeRustBridge
import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URL

/**
 * Expedited Android `WorkManager` worker for zero-foreground lock-screen `Deny` and
 * `Deny & Stop` delivery (Opus M1, M2, M5).
 *
 * Security & reliability invariants:
 * - Strictly rejects anything other than `"deny"` or `"deny_and_interrupt"` (Opus M1).
 * - Signs using the dedicated non-biometric Keystore deny-only P-256 key via
 *   [WaylodeRustBridge.signBackgroundDenyDecision] (never requires Activity or BiometricPrompt).
 * - Authenticates `POST /v1/approvals/deny` with the device Ed25519 relay key over HTTPS
 *   (or strict loopback for local dev).
 * - Cancels the approval notification ONLY on 2xx success; posts an explicit failure/retry
 *   notification instructing the operator to open the app on any error or timeout.
 */
class WaylodeBackgroundDenyWorker(
    appContext: Context,
    params: WorkerParameters,
) : Worker(appContext, params) {

    companion object {
        const val KEY_TICKET_ID = "ticket_id"
        const val KEY_HOST_ID = "host_id"
        const val KEY_INPUT_SHA256 = "input_sha256"
        const val KEY_DECISION = "decision"
        const val KEY_EXPIRES_AT = "expires_at"
        const val KEY_NOTIFICATION_ID = "notification_id"
        const val DENY_ENDPOINT_PATH = "/v1/approvals/deny"
        private const val NETWORK_TIMEOUT_MS = 10_000
    }

    override fun doWork(): Result {
        val ticketId = inputData.getString(KEY_TICKET_ID).orEmpty()
        val hostId = inputData.getString(KEY_HOST_ID).orEmpty()
        val inputSha256 = inputData.getString(KEY_INPUT_SHA256).orEmpty()
        val decision = inputData.getString(KEY_DECISION).orEmpty()
        val expiresAt = inputData.getLong(KEY_EXPIRES_AT, 0L)
        val notificationId = inputData.getInt(KEY_NOTIFICATION_ID, ticketId.hashCode())

        if (decision != "deny" && decision != "deny_and_interrupt") {
            return Result.failure()
        }

        if (ticketId.isEmpty() || hostId.isEmpty() || inputSha256.isEmpty()) {
            postFailureNotification(
                ticketId = ticketId,
                notificationId = notificationId,
                reason = "Missing ticket metadata. Open Waylode to reject this request.",
            )
            return Result.failure()
        }

        return try {
            val signedDecision = WaylodeRustBridge.signBackgroundDenyDecision(
                context = applicationContext,
                hostId = hostId,
                ticketId = ticketId,
                inputSha256 = inputSha256,
                decision = decision,
                expiresAt = expiresAt,
            )
            val bodyBytes = JSONObject().apply {
                put("type", "approval_decide")
                put("decision", signedDecision)
            }.toString().toByteArray(Charsets.UTF_8)

            val delivered = submitSignedDenyToRelay(bodyBytes)
            if (delivered) {
                val manager = applicationContext.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
                manager.cancel(notificationId)
                Result.success()
            } else {
                postFailureNotification(
                    ticketId = ticketId,
                    notificationId = notificationId,
                    reason = "Could not deliver lock-screen Deny to relay. Open Waylode to retry.",
                )
                Result.failure()
            }
        } catch (_: Throwable) {
            postFailureNotification(
                ticketId = ticketId,
                notificationId = notificationId,
                reason = "Background Deny delivery failed. Open Waylode to reject this request.",
            )
            Result.failure()
        }
    }

    private fun submitSignedDenyToRelay(bodyBytes: ByteArray): Boolean {
        val hostPrefs = applicationContext.getSharedPreferences(
            "gitpulse_pinned_hosts",
            Context.MODE_PRIVATE,
        )
        val rawRelayBase = hostPrefs.getString("relay_base_url", null)?.trim() ?: return false
        val httpBase = rawRelayBase
            .replace(Regex("^wss://", RegexOption.IGNORE_CASE), "https://")
            .replace(Regex("^ws://", RegexOption.IGNORE_CASE), "http://")
            .replace(Regex("/v1/tunnel/ws.*$", RegexOption.IGNORE_CASE), "")
            .trimEnd('/')
        val url = URL("$httpBase$DENY_ENDPOINT_PATH")
        val isLoopback = url.host.equals("127.0.0.1", ignoreCase = true) ||
            url.host.equals("localhost", ignoreCase = true) ||
            url.host == "::1"
        if (!url.protocol.equals("https", ignoreCase = true) && !(url.protocol.equals("http", ignoreCase = true) && isLoopback)) {
            return false
        }

        val deviceId = WaylodeRustBridge.getOrCreateDeviceId(applicationContext)
        val authHeaders = WaylodeRustBridge.signRelayRequestWithStoredKey(
            applicationContext,
            deviceId,
            "POST",
            DENY_ENDPOINT_PATH,
            System.currentTimeMillis(),
            bodyBytes,
        )

        val conn = (url.openConnection() as HttpURLConnection).apply {
            requestMethod = "POST"
            connectTimeout = NETWORK_TIMEOUT_MS
            readTimeout = NETWORK_TIMEOUT_MS
            doOutput = true
            setRequestProperty("Content-Type", "application/json")
            for ((k, v) in authHeaders) {
                setRequestProperty(k, v)
            }
        }
        return try {
            conn.outputStream.use { it.write(bodyBytes) }
            conn.responseCode in 200..299
        } finally {
            conn.disconnect()
        }
    }

    private fun postFailureNotification(
        ticketId: String,
        notificationId: Int,
        reason: String,
    ) {
        val deepLinkUri = Uri.parse(
            if (ticketId.isNotEmpty()) "gitpulse://approvals/$ticketId" else "gitpulse://",
        )
        val openAppIntent = Intent(Intent.ACTION_VIEW, deepLinkUri).apply {
            setPackage(applicationContext.packageName)
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val contentIntent = PendingIntent.getActivity(
            applicationContext,
            notificationId xor 0x33,
            openAppIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        // Opus M5: Visible alert without full-screen intent.
        val notification = NotificationCompat.Builder(applicationContext, WaylodeMessagingService.CHANNEL_ID)
            .setSmallIcon(android.R.drawable.ic_dialog_alert)
            .setContentTitle("Deny Delivery Failed")
            .setContentText(reason)
            .setStyle(NotificationCompat.BigTextStyle().bigText(reason))
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setCategory(NotificationCompat.CATEGORY_ERROR)
            .setAutoCancel(true)
            .setContentIntent(contentIntent)
            .build()

        val manager = applicationContext.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        manager.notify(notificationId, notification)
    }
}
