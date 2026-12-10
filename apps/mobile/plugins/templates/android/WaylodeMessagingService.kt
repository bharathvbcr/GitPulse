package com.gitpulse.mobile.push

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.util.Base64
import androidx.core.app.NotificationCompat
import com.gitpulse.crypto.WaylodeRustBridge
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage
import org.json.JSONObject
import java.io.OutputStreamWriter
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.Callable
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException

/**
 * Waylode Android FCM Service (Opus M1, M2, M5, R8, board #18).
 *
 * Security & platform invariants:
 * 1. ALWAYS posts a visible notification for every approval wake so FCM never deprioritizes
 *    high-priority messages (Opus M5).
 * 2. Executes local preview decryption via Rust `libwaylode_protocol.so` (`open_preview`) within
 *    an 8s guard (inside Android's 10s FCM budget) and falls back to a generic banner on timeout/error.
 * 3. Enforces `preview_ct_b64` raw bytes <= 2048 B (`"GPPV"` v1); zero plaintext travels through FCM.
 * 4. Notification actions expose ONLY `Deny` and `Deny & Stop` — NEVER `Approve` (Opus M1).
 *    Tapping the notification opens the app to the native full-bytes approval confirmation sheet.
 * 5. NEVER calls `setFullScreenIntent` (Android 14 compliance, Opus M5).
 */
class WaylodeMessagingService : FirebaseMessagingService() {

    companion object {
        const val CHANNEL_ID = "gitpulse_approvals"
        const val CHANNEL_NAME = "Waylode Approval Requests"
        const val MAX_PREVIEW_CT_BYTES = 2048
        const val DECRYPT_BUDGET_MS = 8_000L

        const val ACTION_DENY = "com.gitpulse.mobile.action.DENY"
        const val ACTION_DENY_AND_INTERRUPT = "com.gitpulse.mobile.action.DENY_AND_INTERRUPT"
        const val EXTRA_TICKET_ID = "ticket_id"
        const val EXTRA_HOST_ID = "host_id"
        const val EXTRA_INPUT_SHA256 = "input_sha256"
        const val EXTRA_EXPIRES_AT = "expires_at"

        const val PUSH_TOKEN_PREFS = "gitpulse_push_token"
        const val KEY_FCM_TOKEN = "fcm_token"
        const val KEY_FCM_TOKEN_UPDATED_AT_MS = "fcm_token_updated_at_ms"
        const val KEY_FCM_TOKEN_SYNCED = "fcm_token_synced"
        const val DEVICE_META_PREFS = "gitpulse_device_meta"
        const val KEY_DEVICE_ID = "device_id"
        const val KEY_RELAY_HTTP_BASE_URL = "relay_http_base_url"
        const val DEFAULT_RELAY_HTTP_BASE_URL = "https://relay.gitpulse.dev"
        const val PUSH_TOKEN_UPLOAD_PATH = "/v1/devices/me/push-token"
    }

    private val decryptExecutor: ExecutorService = Executors.newSingleThreadExecutor { runnable ->
        Thread(runnable, "waylode-fcm-decrypt").apply { isDaemon = true }
    }

    private val tokenUploadExecutor: ExecutorService = Executors.newSingleThreadExecutor { runnable ->
        Thread(runnable, "waylode-fcm-token-upload").apply { isDaemon = true }
    }

    override fun onDestroy() {
        decryptExecutor.shutdownNow()
        tokenUploadExecutor.shutdownNow()
        super.onDestroy()
    }

    override fun onNewToken(token: String) {
        super.onNewToken(token)
        val trimmed = token.trim()
        if (trimmed.isEmpty()) return

        val prefs = applicationContext.getSharedPreferences(PUSH_TOKEN_PREFS, Context.MODE_PRIVATE)
        prefs.edit()
            .putString(KEY_FCM_TOKEN, trimmed)
            .putLong(KEY_FCM_TOKEN_UPDATED_AT_MS, System.currentTimeMillis())
            .putBoolean(KEY_FCM_TOKEN_SYNCED, false)
            .apply()

        enqueueSignedTokenUpload(trimmed)
    }

    override fun onMessageReceived(message: RemoteMessage) {
        ensureNotificationChannel()

        val data = message.data
        val ticketId = data["ticket_id"].orEmpty()
        val hostDevice = data["host_device"] ?: data["host_id"].orEmpty()
        val inputSha256 = data["input_sha256"].orEmpty()
        val expiresAt = data["expires_at"]?.toLongOrNull() ?: 0L
        val previewCtB64 = data["preview_ct_b64"] ?: data["preview_ct"]

        val preview = decryptPreviewWithBudget(previewCtB64, hostDevice)

        val resolvedTicketId = preview?.optString("ticket_id")?.takeIf { it.isNotEmpty() } ?: ticketId
        val resolvedHostId = preview?.optString("host_id")?.takeIf { it.isNotEmpty() } ?: hostDevice
        val resolvedInputSha256 =
            preview?.optString("input_sha256")?.takeIf { it.isNotEmpty() } ?: inputSha256
        val resolvedExpiresAt = preview?.optLong("expires_at", 0L)?.takeIf { it > 0L } ?: expiresAt
        val title = preview?.optString("title")?.takeIf { it.isNotEmpty() }
            ?: "Waylode Approval Required"
        val body = preview?.optString("body")?.takeIf { it.isNotEmpty() }
            ?: "Open Waylode to inspect the full command and verify its hash before deciding."

        postVisibleApprovalNotification(
            ticketId = resolvedTicketId,
            hostId = resolvedHostId,
            inputSha256 = resolvedInputSha256,
            expiresAt = resolvedExpiresAt,
            title = title,
            body = body,
        )
    }

    private fun decryptPreviewWithBudget(previewCtB64: String?, hostDevice: String): JSONObject? {
        if (previewCtB64.isNullOrBlank() || hostDevice.isBlank()) return null
        val future = decryptExecutor.submit(Callable {
            tryDecryptPreview(previewCtB64, hostDevice)
        })
        return try {
            future.get(DECRYPT_BUDGET_MS, TimeUnit.MILLISECONDS)
        } catch (_: TimeoutException) {
            future.cancel(true)
            null
        } catch (_: Throwable) {
            future.cancel(true)
            null
        }
    }

    private fun enqueueSignedTokenUpload(fcmToken: String) {
        tokenUploadExecutor.execute {
            try {
                val metaPrefs = applicationContext.getSharedPreferences(
                    DEVICE_META_PREFS,
                    Context.MODE_PRIVATE,
                )
                val deviceId = metaPrefs.getString(KEY_DEVICE_ID, null)?.trim().orEmpty()
                if (deviceId.isEmpty()) return@execute

                val rawBase = metaPrefs.getString(KEY_RELAY_HTTP_BASE_URL, null)
                    ?.trim()
                    ?.trimEnd('/')
                    ?.takeIf { it.isNotEmpty() }
                    ?: DEFAULT_RELAY_HTTP_BASE_URL
                val parsedUrl = URL("$rawBase$PUSH_TOKEN_UPLOAD_PATH")
                val protocol = parsedUrl.protocol.lowercase()
                val host = parsedUrl.host.lowercase()
                val isLoopback = host == "127.0.0.1" || host == "localhost" || host == "::1" || host == "[::1]"
                if (protocol != "https" && !(protocol == "http" && isLoopback)) {
                    return@execute
                }

                val payloadJson = JSONObject()
                    .put("device_id", deviceId)
                    .put("platform", "fcm")
                    .put("push_token", fcmToken)
                    .toString()
                val bodyBytes = payloadJson.toByteArray(Charsets.UTF_8)

                val authHeaders = WaylodeRustBridge.signRelayRequestWithStoredKey(
                    context = applicationContext,
                    deviceId = deviceId,
                    method = "PUT",
                    requestUri = PUSH_TOKEN_UPLOAD_PATH,
                    timestampMs = System.currentTimeMillis(),
                    bodyBytes = bodyBytes,
                )

                val conn = (parsedUrl.openConnection() as HttpURLConnection).apply {
                    requestMethod = "PUT"
                    connectTimeout = 5_000
                    readTimeout = 5_000
                    doOutput = true
                    setRequestProperty("Content-Type", "application/json")
                    for ((k, v) in authHeaders) {
                        setRequestProperty(k, v)
                    }
                }
                try {
                    OutputStreamWriter(conn.outputStream, Charsets.UTF_8).use { writer ->
                        writer.write(payloadJson)
                    }
                    if (conn.responseCode in 200..299) {
                        val pushPrefs = applicationContext.getSharedPreferences(
                            PUSH_TOKEN_PREFS,
                            Context.MODE_PRIVATE,
                        )
                        pushPrefs.edit().putBoolean(KEY_FCM_TOKEN_SYNCED, true).apply()
                    }
                } finally {
                    conn.disconnect()
                }
            } catch (_: Throwable) {
                // Leave KEY_FCM_TOKEN_SYNCED = false so the foreground app retries on next launch.
            }
        }
    }

    private fun tryDecryptPreview(previewCtB64: String?, hostDevice: String): JSONObject? {
        if (previewCtB64.isNullOrBlank() || hostDevice.isBlank()) return null
        val decoded = try {
            Base64.decode(previewCtB64, Base64.DEFAULT)
        } catch (_: IllegalArgumentException) {
            return null
        }
        if (decoded.isEmpty() || decoded.size > MAX_PREVIEW_CT_BYTES) {
            return null
        }
        val hostPubPrefs = applicationContext.getSharedPreferences(
            "gitpulse_pinned_hosts",
            Context.MODE_PRIVATE,
        )
        val senderPubB64 = hostPubPrefs.getString("ed25519_pub_$hostDevice", null) ?: return null
        val senderPub = try {
            Base64.decode(senderPubB64, Base64.NO_WRAP)
        } catch (_: IllegalArgumentException) {
            return null
        }

        return try {
            val plaintextJson = WaylodeRustBridge.openPreviewWithStoredIdentityKey(
                applicationContext,
                decoded,
                senderPub,
                hostDevice,
            )
            JSONObject(plaintextJson)
        } catch (_: Throwable) {
            null
        }
    }

    private fun postVisibleApprovalNotification(
        ticketId: String,
        hostId: String,
        inputSha256: String,
        expiresAt: Long,
        title: String,
        body: String,
    ) {
        val notificationId = if (ticketId.isNotEmpty()) ticketId.hashCode() else System.currentTimeMillis().toInt()
        val deepLinkUri = Uri.parse(
            if (ticketId.isNotEmpty()) "gitpulse://approvals/$ticketId" else "gitpulse://",
        )
        val openAppIntent = Intent(Intent.ACTION_VIEW, deepLinkUri).apply {
            setPackage(packageName)
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val contentPendingIntent = PendingIntent.getActivity(
            this,
            notificationId,
            openAppIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val denyPendingIntent = buildActionPendingIntent(
            action = ACTION_DENY,
            requestCode = notificationId xor 0x11,
            ticketId = ticketId,
            hostId = hostId,
            inputSha256 = inputSha256,
            expiresAt = expiresAt,
        )
        val denyStopPendingIntent = buildActionPendingIntent(
            action = ACTION_DENY_AND_INTERRUPT,
            requestCode = notificationId xor 0x22,
            ticketId = ticketId,
            hostId = hostId,
            inputSha256 = inputSha256,
            expiresAt = expiresAt,
        )

        // Opus M1: Expose ONLY Deny and Deny & Stop on notifications — NEVER Approve.
        // Opus M5: Always post a visible notification; never use full-screen intents.
        val notification = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.ic_lock_lock)
            .setContentTitle(title)
            .setContentText(body)
            .setStyle(NotificationCompat.BigTextStyle().bigText(body))
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setCategory(NotificationCompat.CATEGORY_MESSAGE)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setAutoCancel(true)
            .setContentIntent(contentPendingIntent)
            .addAction(0, "Deny", denyPendingIntent)
            .addAction(0, "Deny & Stop", denyStopPendingIntent)
            .build()

        val manager = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        manager.notify(notificationId, notification)
    }

    private fun buildActionPendingIntent(
        action: String,
        requestCode: Int,
        ticketId: String,
        hostId: String,
        inputSha256: String,
        expiresAt: Long,
    ): PendingIntent {
        val intent = Intent(this, WaylodeNotificationActionReceiver::class.java).apply {
            this.action = action
            putExtra(EXTRA_TICKET_ID, ticketId)
            putExtra(EXTRA_HOST_ID, hostId)
            putExtra(EXTRA_INPUT_SHA256, inputSha256)
            putExtra(EXTRA_EXPIRES_AT, expiresAt)
        }
        return PendingIntent.getBroadcast(
            this,
            requestCode,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    }

    private fun ensureNotificationChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val manager = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            val channel = NotificationChannel(
                CHANNEL_ID,
                CHANNEL_NAME,
                NotificationManager.IMPORTANCE_HIGH,
            ).apply {
                description = "Encrypted wake notifications for agent approval requests (Deny-only quick actions)."
            }
            manager.createNotificationChannel(channel)
        }
    }
}
