package com.gitpulse.mobile.push

import android.app.NotificationManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/**
 * Handles lock-screen notification quick actions on Android.
 *
 * Opus M1: ONLY accepts `DENY` and `DENY_AND_INTERRUPT`. Any unknown or approve-shaped
 * intent action is dropped without executing.
 */
class WaylodeNotificationActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val decision = when (intent.action) {
            WaylodeMessagingService.ACTION_DENY -> "deny"
            WaylodeMessagingService.ACTION_DENY_AND_INTERRUPT -> "deny_and_interrupt"
            else -> return // Fail closed: never execute approve or unknown actions from notifications.
        }

        val ticketId = intent.getStringExtra(WaylodeMessagingService.EXTRA_TICKET_ID) ?: return
        val hostId = intent.getStringExtra(WaylodeMessagingService.EXTRA_HOST_ID).orEmpty()
        val inputSha256 = intent.getStringExtra(WaylodeMessagingService.EXTRA_INPUT_SHA256).orEmpty()
        val expiresAt = intent.getLongExtra(
            WaylodeMessagingService.EXTRA_EXPIRES_AT,
            System.currentTimeMillis() / 1000L + 300L,
        )

        // Persist pending deny intent synchronously before resuming the app so ControlPlaneProvider
        // immediately drains `gitpulse_pending_denials`, signs with StrongBox/TEE P-256, and dispatches `approval_decide`.
        val prefs = context.getSharedPreferences("gitpulse_pending_denials", Context.MODE_PRIVATE)
        val persisted = prefs.edit()
            .putString(ticketId, "$decision|$hostId|$inputSha256|$expiresAt|${System.currentTimeMillis()}")
            .commit()
        if (!persisted) {
            return
        }

        val manager = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        manager.cancel(ticketId.hashCode())

        val launchIntent = context.packageManager.getLaunchIntentForPackage(context.packageName)?.apply {
            addFlags(
                Intent.FLAG_ACTIVITY_NEW_TASK or
                    Intent.FLAG_ACTIVITY_SINGLE_TOP or
                    Intent.FLAG_ACTIVITY_CLEAR_TOP,
            )
            putExtra("waylode_drain_pending_denials", true)
            putExtra(WaylodeMessagingService.EXTRA_TICKET_ID, ticketId)
        }
        if (launchIntent != null) {
            context.startActivity(launchIntent)
        }
    }
}
