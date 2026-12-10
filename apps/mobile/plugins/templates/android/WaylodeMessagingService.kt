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
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.Callable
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
        const val PUSH_STATE_PREFS = "gitpulse_push_state"
        const val KEY_FCM_TOKEN = "fcm_token"
        const val KEY_FCM_TOKEN_SYNCED = "fcm_token_synced"
        const val PUSH_TOKEN_ENDPOINT_PATH = "/v1/devices/me/push-token"
    }

    override fun onNewToken(token: String) {
        if (token.isBlank()) return
        val pushPrefs = applicationContext.getSharedPreferences(PUSH_STATE_PREFS, Context.MODE_PRIVATE)
        pushPrefs.edit()
            .putString(KEY_FCM_TOKEN, token)
            .putBoolean(KEY_FCM_TOKEN_SYNCED, false)
            .apply()

        val executor = Executors.newSingleThreadExecutor()
        executor.execute {
            try {
                if (uploadPushTokenToRelay(token)) {
                    pushPrefs.edit().putBoolean(KEY_FCM_TOKEN_SYNCED, true).apply()
                }
            } catch (_: Throwable) {
                // Token remains persisted with pending sync; ControlPlaneContext will retry on next launch.
            } finally {
                executor.shutdown()
            }
        }
    }

    override fun onMessageReceived(message: RemoteMessage) {
        ensureNotificationChannel()

        val data = message.data
        val ticketId = data["ticket_id"].orEmpty()
        val hostDevice = data["host_device"] ?: data["host_id"].orEmpty()
        val inputSha256 = data["input_sha256"].orEmpty()
        val outerExpiresAt = data["expires_at"]?.toLongOrNull() ?: 0L
        val previewCtB64 = data["preview_ct_b64"] ?: data["preview_ct"]

        // Opus M5: Enforce a strict cancellable 8s JNI timeout inside Android's 10s FCM budget.
        val preview = decryptPreviewWithCancellableTimeout(previewCtB64, hostDevice)

        val resolvedTicketId = preview?.optString("ticket_id")?.takeIf { it.isNotEmpty() } ?: ticketId
        val resolvedHostId = preview?.optString("host_id")?.takeIf { it.isNotEmpty() } ?: hostDevice
        val resolvedInputSha256 = preview?.optString("input_sha256")?.takeIf { it.isNotEmpty() } ?: inputSha256
        val resolvedExpiresAt = preview?.optLong("expires_at", 0L)?.takeIf { it > 0L } ?: outerExpiresAt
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

    private fun decryptPreviewWithCancellableTimeout(
        previewCtB64: String?,
        hostDevice: String,
    ): JSONObject? {
        if (previewCtB64.isNullOrBlank() || hostDevice.isBlank()) return null
        val executor = Executors.newSingleThreadExecutor()
        val future = executor.submit(Callable<JSONObject?> {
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
        } finally {
            executor.shutdownNow()
        }
    }

    private fun uploadPushTokenToRelay(token: String): Boolean {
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
        val url = URL("$httpBase$PUSH_TOKEN_ENDPOINT_PATH")
        val isLoopback = url.host.equals("127.0.0.1", ignoreCase = true) ||
            url.host.equals("localhost", ignoreCase = true) ||
            url.host == "::1"
        if (!url.protocol.equals("https", ignoreCase = true) && !(url.protocol.equals("http", ignoreCase = true) && isLoopback)) {
            return false
        }

        val payloadBytes = JSONObject().apply {
            put("platform", "android")
            put("token", token)
        }.toString().toByteArray(Charsets.UTF_8)

        val deviceId = WaylodeRustBridge.getOrCreateDeviceId(applicationContext)
        val authHeaders = WaylodeRustBridge.signRelayRequestWithStoredKey(
            applicationContext,
            deviceId,
            "PUT",
            PUSH_TOKEN_ENDPOINT_PATH,
            System.currentTimeMillis(),
            payloadBytes,
        )

        val conn = (url.openConnection() as HttpURLConnection).apply {
            requestMethod = "PUT"
            connectTimeout = 8_000
            readTimeout = 8_000
            doOutput = true
            setRequestProperty("Content-Type", "application/json")
            for ((k, v) in authHeaders) {
                setRequestProperty(k, v)
            }
        }
        return try {
            conn.outputStream.use { it.write(payloadBytes) }
            conn.responseCode in 200..299
        } finally {
            conn.disconnect()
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
