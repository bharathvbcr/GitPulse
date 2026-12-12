package com.gitpulse.mobile.push

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import androidx.core.app.NotificationCompat
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage

/**
 * Waylode Android FCM Service (Opus M1, M2, M5, R8, board #18).
 *
 * Security & platform invariants:
 * 1. ALWAYS posts a visible notification immediately for every approval wake so FCM never
 *    deprioritizes high-priority messages (Opus M5).
 * 2. Metadata-free wakes: zero command/repo metadata travels through FCM and no blocking
 *    JNI preview decryption runs inside `onMessageReceived`.
 * 3. Notification actions expose ONLY `Deny` and `Deny & Stop` — NEVER `Approve` (Opus M1).
 *    Tapping the notification opens the app to the native full-bytes approval confirmation sheet.
 * 4. NEVER calls `setFullScreenIntent` (Android 14 compliance, Opus M5).
 */
class WaylodeMessagingService : FirebaseMessagingService() {

    companion object {
        const val CHANNEL_ID = "gitpulse_approvals"
        const val CHANNEL_NAME = "Waylode Approval Requests"

        const val ACTION_DENY = "com.gitpulse.mobile.action.DENY"
        const val ACTION_DENY_AND_INTERRUPT = "com.gitpulse.mobile.action.DENY_AND_INTERRUPT"
        const val EXTRA_DECISION = "decision"
        const val EXTRA_TICKET_ID = "ticket_id"
        const val EXTRA_HOST_ID = "host_id"
        const val EXTRA_INPUT_SHA256 = "input_sha256"
        const val EXTRA_EXPIRES_AT = "expires_at"

        private const val GENERIC_TITLE = "Waylode Approval Required"
        private const val GENERIC_BODY =
            "Open Waylode to inspect the full command and verify its hash before deciding."
    }

    override fun onMessageReceived(message: RemoteMessage) {
        ensureNotificationChannel()

        val data = message.data
        val ticketId = data["ticket_id"].orEmpty()
        val hostDevice = data["host_device"] ?: data["host_id"].orEmpty()
        val inputSha256 = data["input_sha256"].orEmpty()
        val expiresAt = data["expires_at"]?.toLongOrNull() ?: 0L

        postVisibleApprovalNotification(
            ticketId = ticketId,
            hostId = hostDevice,
            inputSha256 = inputSha256,
            expiresAt = expiresAt,
            title = GENERIC_TITLE,
            body = GENERIC_BODY,
        )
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
        // Opus M1: ONLY allow Deny and Deny & Stop; never Approve.
        val decision = when (action) {
            ACTION_DENY -> "deny"
            ACTION_DENY_AND_INTERRUPT -> "deny_and_interrupt"
            else -> return PendingIntent.getActivity(
                this,
                requestCode,
                Intent(Intent.ACTION_VIEW, Uri.parse("gitpulse://")).apply {
                    setPackage(packageName)
                    flags = Intent.FLAG_ACTIVITY_NEW_TASK or
                        Intent.FLAG_ACTIVITY_CLEAR_TOP or
                        Intent.FLAG_ACTIVITY_SINGLE_TOP
                },
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
        }

        // Metadata-free wakes omit ticket_id; open the inbox without signing when blank.
        // Use an activity PendingIntent directly to comply with Android 12+ notification
        // trampoline restrictions (which block startActivity from a BroadcastReceiver).
        val actionUri = if (ticketId.isBlank()) {
            Uri.parse("gitpulse://")
        } else {
            Uri.Builder()
                .scheme("gitpulse")
                .authority("")
                .appendQueryParameter("waylode_action", decision)
                .appendQueryParameter("ticket_id", ticketId)
                .apply {
                    if (hostId.isNotEmpty()) appendQueryParameter("host_id", hostId)
                    if (inputSha256.isNotEmpty()) appendQueryParameter("input_sha256", inputSha256)
                    if (expiresAt > 0L) appendQueryParameter("expires_at", expiresAt.toString())
                }
                .build()
        }

        val launchIntent = Intent(Intent.ACTION_VIEW, actionUri).apply {
            setPackage(packageName)
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or
                Intent.FLAG_ACTIVITY_CLEAR_TOP or
                Intent.FLAG_ACTIVITY_SINGLE_TOP
            if (ticketId.isNotBlank()) {
                putExtra(EXTRA_DECISION, decision)
                putExtra(EXTRA_TICKET_ID, ticketId)
                putExtra(EXTRA_HOST_ID, hostId)
                putExtra(EXTRA_INPUT_SHA256, inputSha256)
                putExtra(EXTRA_EXPIRES_AT, expiresAt)
            }
        }
        return PendingIntent.getActivity(
            this,
            requestCode,
            launchIntent,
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
                description = "Metadata-free wake notifications for agent approval requests (Deny-only quick actions)."
            }
            manager.createNotificationChannel(channel)
        }
    }
}
