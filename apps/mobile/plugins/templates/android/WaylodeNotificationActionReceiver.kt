package com.gitpulse.mobile.push

import android.app.NotificationManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.net.Uri

/**
 * Handles lock-screen notification quick actions on Android.
 *
 * Opus M1 & M2: ONLY accepts `DENY` and `DENY_AND_INTERRUPT`. Any unknown or approve-shaped
 * intent action is dropped without executing. Launches the app via a quick-deny deep link so
 * the foreground activity can prompt BiometricPrompt and sign with StrongBox P-256.
 */
class WaylodeNotificationActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val decision = when (intent.action) {
            WaylodeMessagingService.ACTION_DENY -> "deny"
            WaylodeMessagingService.ACTION_DENY_AND_INTERRUPT -> "deny_and_interrupt"
            else -> return // Fail closed: never execute approve or unknown actions from notifications.
        }

        val ticketId = intent.getStringExtra(WaylodeMessagingService.EXTRA_TICKET_ID)
            ?.takeIf { it.isNotBlank() } ?: return
        val hostId = intent.getStringExtra(WaylodeMessagingService.EXTRA_HOST_ID).orEmpty()
        val inputSha256 = intent.getStringExtra(WaylodeMessagingService.EXTRA_INPUT_SHA256).orEmpty()
        val expiresAt = intent.getLongExtra(WaylodeMessagingService.EXTRA_EXPIRES_AT, 0L)

        val uriBuilder = Uri.Builder()
            .scheme("gitpulse")
            .authority("approvals")
            .appendPath(ticketId)
            .appendQueryParameter("quick_deny", decision)
        if (hostId.isNotEmpty()) {
            uriBuilder.appendQueryParameter("host_id", hostId)
        }
        if (inputSha256.isNotEmpty()) {
            uriBuilder.appendQueryParameter("input_sha256", inputSha256)
        }
        if (expiresAt > 0L) {
            uriBuilder.appendQueryParameter("expires_at", expiresAt.toString())
        }

        val launchIntent = Intent(Intent.ACTION_VIEW, uriBuilder.build()).apply {
            setPackage(context.packageName)
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or
                Intent.FLAG_ACTIVITY_CLEAR_TOP or
                Intent.FLAG_ACTIVITY_SINGLE_TOP
        }
        context.startActivity(launchIntent)

        val manager = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        manager.cancel(ticketId.hashCode())
    }
}
