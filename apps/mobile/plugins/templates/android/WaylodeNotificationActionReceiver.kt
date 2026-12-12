package com.gitpulse.mobile.push

import android.app.NotificationManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.net.Uri

/**
 * Handles lock-screen notification quick actions on Android by routing Deny intents
 * to the main activity for foreground biometric P-256 signing in ControlPlaneProvider.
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

        val ticketId = intent.getStringExtra(WaylodeMessagingService.EXTRA_TICKET_ID)
            ?.takeIf { it.isNotBlank() }
        val hostId = intent.getStringExtra(WaylodeMessagingService.EXTRA_HOST_ID).orEmpty()
        val inputSha256 = intent.getStringExtra(WaylodeMessagingService.EXTRA_INPUT_SHA256).orEmpty()
        val expiresAt = intent.getLongExtra(WaylodeMessagingService.EXTRA_EXPIRES_AT, 0L)

        val actionUri = if (ticketId == null) {
            // Metadata-free wake with no ticket_id: open inbox so the app syncs open tickets.
            Uri.parse("gitpulse://")
        } else {
            val manager = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            manager.cancel(ticketId.hashCode())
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
            setPackage(context.packageName)
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or
                Intent.FLAG_ACTIVITY_CLEAR_TOP or
                Intent.FLAG_ACTIVITY_SINGLE_TOP
            if (ticketId != null) {
                putExtra(WaylodeMessagingService.EXTRA_DECISION, decision)
                putExtra(WaylodeMessagingService.EXTRA_TICKET_ID, ticketId)
                putExtra(WaylodeMessagingService.EXTRA_HOST_ID, hostId)
                putExtra(WaylodeMessagingService.EXTRA_INPUT_SHA256, inputSha256)
                putExtra(WaylodeMessagingService.EXTRA_EXPIRES_AT, expiresAt)
            }
        }
        context.startActivity(launchIntent)
    }
}
